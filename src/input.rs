//! A native Unicode EDIT owns input, selection, clipboard and IME. Its isolated
//! layered host contributes no pixels; the board paints the text and caret.
use crate::paint::{Canvas, Ink, Palette, wide};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::*,
    UI::{
        Controls::{EM_CHARFROMPOS, EM_GETSEL, EM_POSFROMCHAR, EM_SETLIMITTEXT, EM_SETSEL},
        Input::{Ime::*, KeyboardAndMouse::*},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

pub const WM_FINISH: u32 = WM_APP + 3;
pub const WM_INPUT_CHANGED: u32 = WM_APP + 6;
const CLASS: windows_sys::core::PCWSTR = windows_sys::core::w!("TodoBoard.NewItem");
const TEXT_LIMIT: usize = 512;

#[derive(Default)]
struct Composition {
    active: bool,
    text: Vec<u16>,
    cursor: usize,
}
thread_local! { static IME: RefCell<Composition> = RefCell::new(Composition::default()); }

pub struct Input {
    host: HWND,
    pub handle: HWND,
    offset: i32,
    bounds: Cell<Option<(i32, i32, i32, i32)>>,
    stops: Vec<(usize, i32)>,
}

pub fn register(instance: HINSTANCE) -> bool {
    let class = WNDCLASSW {
        lpfnWndProc: Some(DefWindowProcW),
        hInstance: instance,
        lpszClassName: CLASS,
        ..WNDCLASSW::default()
    };
    unsafe { RegisterClassW(&class) != 0 }
}

impl Input {
    pub fn new(board: HWND, instance: HINSTANCE, text: &str) -> Option<Self> {
        unsafe {
            let host = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED,
                CLASS,
                null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                board,
                null_mut(),
                instance,
                null(),
            );
            if host.is_null() {
                return None;
            }
            if SetLayeredWindowAttributes(host, 0, 0, LWA_ALPHA) == 0 {
                DestroyWindow(host);
                return None;
            }
            let edit = CreateWindowExW(
                0,
                windows_sys::core::w!("EDIT"),
                wide(text).as_ptr(),
                WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32,
                0,
                0,
                1,
                1,
                host,
                null_mut(),
                instance,
                null(),
            );
            if edit.is_null() || SetWindowSubclass(edit, Some(proc), 1, board as usize) == 0 {
                DestroyWindow(host);
                return None;
            }
            SendMessageW(edit, EM_SETLIMITTEXT, TEXT_LIMIT, 0);
            SendMessageW(edit, EM_SETSEL, 0, -1);
            SendMessageW(edit, EM_SETSEL, usize::MAX, 0);
            Some(Self {
                host,
                handle: edit,
                offset: 0,
                bounds: Cell::new(None),
                stops: vec![],
            })
        }
    }

    pub fn position(&self, bounds: RECT) {
        let width = (bounds.right - bounds.left).max(1);
        let height = (bounds.bottom - bounds.top).max(1);
        let bounds_now = (bounds.left, bounds.top, width, height);
        if self.bounds.replace(Some(bounds_now)) == Some(bounds_now) {
            return;
        }
        unsafe {
            SetWindowPos(
                self.host,
                HWND_TOPMOST,
                bounds.left,
                bounds.top,
                width,
                height,
                SWP_NOACTIVATE,
            );
            MoveWindow(self.handle, 0, 0, width, height, 0);
        }
    }

    pub fn focus(&self) {
        unsafe {
            ShowWindow(self.host, SW_SHOW);
            SetForegroundWindow(self.host);
            SetFocus(self.handle);
        }
    }

    pub fn text(&self) -> String {
        String::from_utf16_lossy(&self.utf16())
    }

    fn utf16(&self) -> Vec<u16> {
        unsafe {
            let n = GetWindowTextLengthW(self.handle).max(0) as usize;
            let mut text = vec![0; n + 1];
            let read = GetWindowTextW(self.handle, text.as_mut_ptr(), text.len() as i32);
            text.truncate(read.max(0) as usize);
            text
        }
    }

    pub fn click(&self, x: i32) {
        if IME.with(|state| state.borrow().active) {
            return;
        }
        if let Some(&(index, _)) = self.stops.iter().min_by_key(|(_, px)| (x - px).abs()) {
            unsafe {
                SendMessageW(self.handle, EM_SETSEL, index, index as isize);
            }
        }
    }

    fn selected(&self, len: usize) -> (usize, usize, usize) {
        let (mut first, mut last) = (0u32, 0u32);
        unsafe {
            SendMessageW(
                self.handle,
                EM_GETSEL,
                (&mut first as *mut u32) as usize,
                (&mut last as *mut u32) as isize,
            );
            let (start, end) = ((first as usize).min(len), (last as usize).min(len));
            // Win32 reports the sorted endpoints. Look up the native caret to detect a backward selection.
            let mut caret = POINT::default();
            let anchor_pos = SendMessageW(self.handle, EM_POSFROMCHAR, start, 0);
            let char_at = |x: i32, y: i32| {
                SendMessageW(
                    self.handle,
                    EM_CHARFROMPOS,
                    0,
                    (((y as u16 as u32) << 16) | (x as u16 as u32)) as isize,
                ) as u16 as usize
            };
            let position = if start != end
                && GetFocus() == self.handle
                && GetCaretPos(&mut caret) != 0
                && ((anchor_pos != -1 && (anchor_pos as u16 as i16) as i32 == caret.x)
                    || (caret.x <= 2 && char_at(caret.x, caret.y) == start))
            {
                start
            } else {
                end
            };
            (start, end, position)
        }
    }

    pub fn draw(
        &mut self,
        canvas: &mut Canvas,
        row: RECT,
        clip: RECT,
        palette: Palette,
        blink: bool,
    ) {
        if clip.right <= clip.left || clip.bottom <= clip.top {
            return;
        }
        let mut text = self.utf16();
        let (start, end, position) = self.selected(text.len());
        let focused = unsafe { GetFocus() == self.handle };
        let comp = IME.with(|state| {
            let state = state.borrow();
            (state.text.clone(), state.cursor)
        });
        let mut caret = position;
        if !comp.0.is_empty() {
            text.splice(start..end, comp.0.iter().copied());
            caret = start + comp.1.min(comp.0.len());
        }
        let (height, advance) = canvas.text_metrics(&text);
        let y = (row.top + row.bottom - height) / 2;
        let width = (clip.right - clip.left - 2).max(0);
        self.offset = self.offset.clamp(0, (advance[text.len()] - width).max(0));
        self.offset = self
            .offset
            .clamp((advance[caret] - width).max(0), advance[caret]);
        let x = row.left - self.offset;
        self.stops.clear();
        if comp.0.is_empty() {
            for (i, &advance) in advance.iter().enumerate() {
                if !text.get(i).is_some_and(|n| (0xdc00..=0xdfff).contains(n)) {
                    self.stops.push((i, x + advance));
                }
            }
        }
        let bar = |canvas: &mut Canvas, left, right, top, bottom, ink: Ink| {
            let (left, right) = (clip.left.max(left), clip.right.min(right));
            let (top, bottom) = (clip.top.max(top), clip.bottom.min(bottom));
            if left < right && top < bottom {
                canvas.rect(left, top, right - left, bottom - top, ink);
            }
        };
        if focused && end > start && comp.0.is_empty() {
            bar(
                canvas,
                x + advance[start],
                x + advance[end],
                y,
                y + height,
                palette.active,
            );
        }
        canvas.inline_text(&text, POINT { x, y }, clip, palette.ink);
        if focused && !comp.0.is_empty() {
            bar(
                canvas,
                x + advance[start],
                x + advance[start + comp.0.len()],
                y + height - 1,
                y + height,
                palette.ink,
            );
        }
        if focused && (blink || !comp.0.is_empty()) && (start == end || !comp.0.is_empty()) {
            bar(
                canvas,
                x + advance[caret],
                x + advance[caret] + 1,
                y + 1,
                y + height - 1,
                palette.ink,
            );
        }
        if focused {
            let p = POINT {
                x: (x + advance[caret] - clip.left).max(0),
                y: y + height - clip.top,
            };
            unsafe {
                let context = ImmGetContext(self.handle);
                if !context.is_null() {
                    ImmSetCandidateWindow(
                        context,
                        &CANDIDATEFORM {
                            dwIndex: 0,
                            dwStyle: CFS_CANDIDATEPOS,
                            ptCurrentPos: p,
                            rcArea: RECT::default(),
                        },
                    );
                    ImmReleaseContext(self.handle, context);
                }
            }
        }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.host);
        }
    }
}

unsafe extern "system" fn proc(
    hwnd: HWND,
    m: u32,
    w: WPARAM,
    mut l: LPARAM,
    id: usize,
    owner: usize,
) -> LRESULT {
    unsafe {
        let board = owner as HWND;
        match m {
            WM_IME_SETCONTEXT if w != 0 => l &= !(ISC_SHOWUICOMPOSITIONWINDOW as usize as isize),
            WM_IME_STARTCOMPOSITION => IME.with(|s| s.borrow_mut().active = true),
            WM_IME_ENDCOMPOSITION => IME.with(|s| *s.borrow_mut() = Composition::default()),
            WM_IME_COMPOSITION => {
                let flags = l as u32;
                let context = ImmGetContext(hwnd);
                if !context.is_null() {
                    IME.with(|s| {
                        let mut state = s.borrow_mut();
                        if flags & GCS_RESULTSTR != 0 {
                            state.text.clear();
                        }
                        if flags & GCS_COMPSTR != 0 {
                            let bytes =
                                ImmGetCompositionStringW(context, GCS_COMPSTR, null_mut(), 0);
                            state.text.resize(bytes.max(0) as usize / 2, 0);
                            if bytes > 0 {
                                ImmGetCompositionStringW(
                                    context,
                                    GCS_COMPSTR,
                                    state.text.as_mut_ptr().cast(),
                                    bytes as u32,
                                );
                            }
                        }
                        state.cursor =
                            ImmGetCompositionStringW(context, GCS_CURSORPOS, null_mut(), 0).max(0)
                                as usize;
                    });
                    ImmReleaseContext(hwnd, context);
                }
            }
            WM_KEYDOWN if w == VK_RETURN as usize || w == VK_ESCAPE as usize => {
                let context = ImmGetContext(hwnd);
                let composing = IME.with(|s| s.borrow().active)
                    || (!context.is_null()
                        && ImmGetCompositionStringW(context, GCS_COMPSTR, null_mut(), 0) > 0);
                if !context.is_null() {
                    ImmReleaseContext(hwnd, context);
                }
                if !composing {
                    PostMessageW(
                        board,
                        WM_FINISH,
                        usize::from(w == VK_RETURN as usize),
                        hwnd as isize,
                    );
                    return 0;
                }
            }
            WM_CHAR if w == 13 || w == 27 => return 0,
            WM_CHAR if w == 1 => {
                SendMessageW(hwnd, EM_SETSEL, 0, -1);
                return 0;
            }
            WM_CONTEXTMENU | WM_MBUTTONUP => {
                PostMessageW(board, m, w, l);
                return 0;
            }
            WM_NCDESTROY => {
                IME.with(|s| *s.borrow_mut() = Composition::default());
                RemoveWindowSubclass(hwnd, Some(proc), id);
            }
            _ => {}
        }
        let result = DefSubclassProc(hwnd, m, w, l);
        if matches!(
            m,
            WM_SETFOCUS
                | WM_KILLFOCUS
                | WM_CHAR
                | WM_UNICHAR
                | WM_SETTEXT
                | WM_KEYDOWN
                | WM_CUT
                | WM_PASTE
                | WM_CLEAR
                | WM_UNDO
                | EM_SETSEL
                | WM_IME_COMPOSITION
                | WM_IME_STARTCOMPOSITION
                | WM_IME_ENDCOMPOSITION
        ) {
            PostMessageW(board, WM_INPUT_CHANGED, 0, hwnd as isize);
        }
        result
    }
}
