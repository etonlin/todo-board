use crate::{
    codex::Conversation,
    dialog,
    input::{self, Input},
    model::{self, MAX_WIDTH, MIN_WIDTH, State, Theme, Typography},
    paint::{Canvas, Ink, Palette, wide},
    worker::{self, Pending},
};
use std::{
    cell::RefCell,
    io,
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};

const CLASS: windows_sys::core::PCWSTR = windows_sys::core::w!("TodoBoard.NativeWindow");
const APP_ICON: windows_sys::core::PCWSTR = 101usize as _; // todo-board.rc
const WM_FEED: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const WM_REPORT: u32 = WM_APP + 4;
const WM_REDRAW: u32 = WM_APP + 5;
const EDGE_TIMER: usize = 1;
const CARET_TIMER: usize = 2;
const LEAVE: u32 = 0x02a3;

#[derive(Clone)]
enum Row {
    Draft,
    Todo(u64, String),
    Chat(Option<u64>, Conversation),
    Rule,
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum Hit {
    None,
    Plus,
    Grip,
    Resize(bool), // true on the left edge
    Edit,
    Trash(u64),
    Todo(u64),
    Chat(Option<u64>, String, bool),
}
enum Drag {
    Move {
        start: POINT,
        origin: POINT,
        active: bool,
    },
    Resize {
        left: bool,
        mouse_x: i32,
        origin: POINT,
        width: i32,
        original_width: Option<i32>,
    },
    Chat {
        id: String,
        began_on_dot: bool,
        start: POINT,
        active: bool,
        target: Option<u64>,
        point: POINT,
    },
    Click(Hit),
}
struct Draft {
    todo: Option<u64>,
    input: Input,
    caret_visible: bool,
}
struct App {
    hwnd: HWND,
    instance: HINSTANCE,
    path: PathBuf,
    state: State,
    feed: Vec<Conversation>,
    pending: Arc<Mutex<Pending>>,
    rows: Vec<(i32, i32, Row)>,
    hover: Hit,
    drag: Option<Drag>,
    draft: Option<Draft>,
    scroll: i32,
    max_scroll: i32,
    dpi: i32,
    width: i32,
    height: i32,
    hidden: bool,
    origin: POINT,
    tray_created: u32,
    tray_icon: HICON,
    error: Option<String>,
}
thread_local! { static APP: RefCell<Option<App>> = const { RefCell::new(None) }; }

fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|x| x.try_borrow_mut().ok().and_then(|mut b| b.as_mut().map(f)))
}
fn point(l: LPARAM) -> POINT {
    POINT {
        x: (l as u16 as i16) as i32,
        y: ((l >> 16) as u16 as i16) as i32,
    }
}
fn inside(rc: RECT, p: POINT) -> bool {
    p.x >= rc.left && p.x < rc.right && p.y >= rc.top && p.y < rc.bottom
}
fn rect(l: i32, t: i32, r: i32, b: i32) -> RECT {
    RECT {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}
fn monitor_work(point: POINT) -> RECT {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    unsafe {
        if GetMonitorInfoW(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST), &mut info) == 0 {
            return rect(0, 0, 800, 600);
        }
    }
    info.rcWork
}
fn set_cursor(id: windows_sys::core::PCWSTR) {
    unsafe {
        SetCursor(LoadCursorW(null_mut(), id));
    }
}

impl App {
    fn d(&self, n: i32) -> i32 {
        (n * self.dpi + 48) / 96
    }
    fn persist(&mut self) {
        if let Err(e) = self.state.save(&self.path)
            && self.error.is_none()
        {
            self.error = Some(format!("待办数据未能保存。\n\n{e}"));
            unsafe {
                PostMessageW(self.hwnd, WM_REPORT, 0, 0);
            }
        }
    }
    fn layout(&mut self) {
        let proposed = unsafe { GetDpiForWindow(self.hwnd) };
        if proposed > 0 && self.dpi != proposed as i32 {
            self.dpi = proposed as i32;
        }
        let guard = self.d(7);
        let mut rows = Vec::new();
        let mut y = guard;
        let rowh = self.d(self.state.typography.row_height());
        let mut add = |row: Row, h: i32| {
            rows.push((y, y + h, row));
            y += h;
        };
        if self.draft.as_ref().is_some_and(|d| d.todo.is_none()) {
            add(Row::Draft, rowh);
        }
        for todo in &self.state.todos {
            add(Row::Todo(todo.id, todo.text.clone()), rowh);
            for c in &todo.attached {
                add(Row::Chat(Some(todo.id), c.clone()), rowh);
            }
        }
        let free = self.state.free_rows(&self.feed);
        if !free.is_empty() && !self.state.todos.is_empty() {
            add(Row::Rule, self.d(9));
        }
        for c in free {
            add(Row::Chat(None, c.clone()), rowh);
        }
        self.rows = rows;
        let work = monitor_work(self.origin);
        let full = (y + guard).max(self.d(44));
        self.height = full.min((work.bottom - work.top - self.d(12)).max(self.d(44)));
        self.width = self
            .d(self
                .state
                .width
                .unwrap_or_else(|| self.state.theme.default_width()))
            .min((work.right - work.left).max(1));
        self.max_scroll = full - self.height;
        self.scroll = self.scroll.clamp(0, self.max_scroll);
    }
    fn grip(&self) -> RECT {
        rect(
            self.width - self.d(56),
            self.d(8),
            self.width - self.d(32),
            self.d(35),
        )
    }
    fn plus(&self) -> RECT {
        rect(
            self.width - self.d(31),
            self.d(8),
            self.width - self.d(7),
            self.d(35),
        )
    }
    fn actual_position(&self) -> POINT {
        let rc = monitor_work(self.origin);
        POINT {
            x: self
                .origin
                .x
                .clamp(rc.left, (rc.right - self.width).max(rc.left)),
            y: self
                .origin
                .y
                .clamp(rc.top, (rc.bottom - self.height).max(rc.top)),
        }
    }
    fn render(&mut self) {
        self.layout();
        if self.hidden {
            return;
        }
        let Some(mut c) = Canvas::new(
            self.width,
            self.height,
            self.d(self.state.typography.font_size),
        ) else {
            return;
        };
        let p = Palette::for_theme(self.state.theme);
        let g = self.d(6);
        let h = self.height;
        let w = self.width;
        let line = self.d(1).max(1);
        c.panel(self.d(11), p.panel);
        let target = match &self.drag {
            Some(Drag::Chat {
                active: true,
                target,
                ..
            }) => *target,
            _ => None,
        };
        for (top, bottom, row) in &self.rows {
            let (top, bottom) = (top - self.scroll, bottom - self.scroll);
            if bottom <= g || top >= h - g {
                continue;
            }
            let cy = (top + bottom) / 2;
            let active_ctrl = top < self.d(37);
            let right = if active_ctrl {
                w - self.d(60)
            } else {
                w - self.d(14)
            };
            let line_top = top.max(g);
            let line_bot = bottom.min(h - g);
            let usable = line_bot - line_top;
            let text = |x| rect(x, line_top, right, line_bot);
            match row {
                Row::Draft => {}
                Row::Rule => c.rect(self.d(11), cy, w - self.d(22), line, p.divider),
                Row::Todo(id, title) => {
                    if target == Some(*id) {
                        c.rect(g, line_top, w - g * 2, usable, p.active);
                    }
                    if self.hover == Hit::Trash(*id) && cy >= g && cy < h - g {
                        c.rect(self.d(8), cy - self.d(10), self.d(24), self.d(20), p.hover);
                    }
                    if cy >= g + self.d(7) && cy < h - g - self.d(6) {
                        trash(&mut c, self.d(20), cy, self.d(1), p.muted);
                    }
                    if self.draft.as_ref().is_none_or(|d| d.todo != Some(*id)) {
                        c.text(title, text(self.d(37)), p.ink);
                    }
                }
                Row::Chat(owner, chat) => {
                    let is_drag =
                        matches!(&self.drag,Some(Drag::Chat{id, active:true,..}) if *id==chat.id);
                    if matches!(&self.hover,Hit::Chat(_,id,_) if *id==chat.id) || is_drag {
                        c.rect(g, line_top, w - g * 2, usable, p.hover);
                    }
                    let x = self.d(if owner.is_some() { 35 } else { 20 });
                    if cy >= g + self.d(7) && cy < h - g - self.d(7) {
                        c.status_dot(
                            POINT { x, y: cy },
                            self.d(4),
                            self.d(6),
                            self.state.display_status(chat),
                            p,
                        );
                        c.agent_icon(
                            POINT {
                                x: x + self.d(17),
                                y: cy,
                            },
                            self.d(13),
                            chat.agent(),
                            p,
                        );
                    }
                    c.text(
                        &chat.title,
                        text(x + self.d(29)),
                        if owner.is_some() { p.muted } else { p.ink },
                    );
                }
            }
        }
        let grip = self.grip();
        let plus = self.plus();
        if self.hover == Hit::Grip {
            c.rect(
                grip.left,
                grip.top,
                grip.right - grip.left,
                grip.bottom - grip.top,
                p.hover,
            );
        }
        if self.hover == Hit::Plus {
            c.rect(
                plus.left,
                plus.top,
                plus.right - plus.left,
                plus.bottom - plus.top,
                p.hover,
            );
        }
        let gx = (grip.left + grip.right) / 2;
        let gy = (grip.top + grip.bottom) / 2;
        for x in [-2_i32, 2] {
            for y in [-4_i32, 0, 4] {
                c.dot(
                    gx + self.d(x.abs()) * x.signum(),
                    gy + self.d(y.abs()) * y.signum(),
                    line,
                    p.muted,
                );
            }
        }
        let x = (plus.left + plus.right) / 2;
        let y = (plus.top + plus.bottom) / 2;
        c.rect(x - self.d(5), y, self.d(11), line, p.ink);
        c.rect(x, y - self.d(5), line, self.d(11), p.ink);
        if self.max_scroll > 0 {
            let track = (h - self.d(46)).max(1);
            let bar = ((track as i64 * i64::from(h)) / i64::from(h + self.max_scroll)) as i32;
            let offset =
                ((track - bar) as i64 * i64::from(self.scroll) / i64::from(self.max_scroll)) as i32;
            c.rect(
                w - self.d(4),
                self.d(39) + offset,
                self.d(2),
                bar.max(line),
                p.divider,
            );
        }
        let pos = self.actual_position();
        if let Some((row, clip)) = self.edit_rects()
            && let Some(d) = &mut self.draft
        {
            d.input.position(rect(
                clip.left + pos.x,
                clip.top + pos.y,
                clip.right + pos.x,
                clip.bottom + pos.y,
            ));
            d.input.draw(&mut c, row, clip, p, d.caret_visible);
        }
        c.show(self.hwnd, pos.x, pos.y);
    }
    fn edit_rects(&self) -> Option<(RECT, RECT)> {
        let draft = self.draft.as_ref()?;
        let (top, bottom, _) = self.rows.iter().find(|(_, _, row)| match row {
            Row::Draft => draft.todo.is_none(),
            Row::Todo(id, _) => draft.todo == Some(*id),
            _ => false,
        })?;
        let (top, bottom) = (top - self.scroll, bottom - self.scroll);
        let right = self.width - self.d(if top < self.d(37) { 60 } else { 14 });
        let left = self.d(37);
        let g = self.d(6);
        Some((
            rect(left, top, right, bottom),
            rect(left, top.max(g), right, bottom.min(self.height - g)),
        ))
    }
    fn position_edit(&self) {
        if let Some((_, clip)) = self.edit_rects()
            && let Some(d) = &self.draft
        {
            let pos = self.actual_position();
            d.input.position(rect(
                clip.left + pos.x,
                clip.top + pos.y,
                clip.right + pos.x,
                clip.bottom + pos.y,
            ));
        }
    }
    fn resize(&mut self, x: i32) {
        let Some(Drag::Resize {
            left,
            mouse_x,
            origin,
            width,
            original_width,
        }) = self.drag
        else {
            return;
        };
        if x == mouse_x {
            self.state.width = original_width;
            self.origin = origin;
        } else {
            let work = monitor_work(origin);
            let right = origin.x + width;
            let available = if left {
                right - work.left
            } else {
                work.right - origin.x
            };
            let max = available.min(self.d(MAX_WIDTH)).max(1);
            let min = self.d(MIN_WIDTH).min(max);
            let dx = x - mouse_x;
            let px = (width + if left { -dx } else { dx }).clamp(min, max);
            let logical = ((px * 96 + self.dpi / 2) / self.dpi).clamp(MIN_WIDTH, MAX_WIDTH);
            self.state.width = Some(logical);
            self.origin = POINT {
                x: if left {
                    right - self.d(logical).min(work.right - work.left)
                } else {
                    origin.x
                },
                y: origin.y,
            };
        }
        set_cursor(IDC_SIZEWE);
        self.render();
    }
    fn hit(&self, p: POINT) -> Hit {
        if p.y >= 0 && p.y < self.height {
            if (0..self.d(7)).contains(&p.x) {
                return Hit::Resize(true);
            }
            if (self.width - self.d(7)..self.width).contains(&p.x) {
                return Hit::Resize(false);
            }
        }
        if inside(self.plus(), p) {
            return Hit::Plus;
        }
        if inside(self.grip(), p) {
            return Hit::Grip;
        }
        if p.x < 0 || p.x >= self.width || p.y < self.d(5) || p.y >= self.height - self.d(5) {
            return Hit::None;
        }
        if self.edit_rects().is_some_and(|(_, clip)| inside(clip, p)) {
            return Hit::Edit;
        }
        let y = p.y + self.scroll;
        self.rows
            .iter()
            .find(|(t, b, _)| y >= *t && y < *b)
            .map_or(Hit::None, |(_, _, row)| match row {
                Row::Todo(id, _) => {
                    if (self.d(7)..self.d(34)).contains(&p.x) {
                        Hit::Trash(*id)
                    } else {
                        Hit::Todo(*id)
                    }
                }
                Row::Chat(parent, c) => Hit::Chat(
                    *parent,
                    c.id.clone(),
                    parent.is_some() && (self.d(28)..self.d(43)).contains(&p.x),
                ),
                _ => Hit::None,
            })
    }
    fn target(&self, p: POINT) -> Option<u64> {
        match self.hit(p) {
            Hit::Todo(i) | Hit::Trash(i) | Hit::Chat(Some(i), _, _) => Some(i),
            _ => None,
        }
    }
    fn begin(&mut self, p: POINT) {
        let item = self.hit(p);
        if self.draft.is_some() && matches!(item, Hit::None | Hit::Chat(..)) {
            self.finish_draft(false);
            return;
        }
        let mut screen = p;
        unsafe {
            ClientToScreen(self.hwnd, &mut screen);
        }
        self.drag = match item {
            Hit::Grip => Some(Drag::Move {
                start: screen,
                origin: self.actual_position(),
                active: false,
            }),
            Hit::Resize(left) => Some(Drag::Resize {
                left,
                mouse_x: screen.x,
                origin: self.actual_position(),
                width: self.width,
                original_width: self.state.width,
            }),
            Hit::Chat(_, ref id, dot) => Some(Drag::Chat {
                id: id.clone(),
                began_on_dot: dot,
                start: screen,
                active: false,
                target: None,
                point: p,
            }),
            Hit::Plus | Hit::Edit | Hit::Todo(_) | Hit::Trash(_) => Some(Drag::Click(item)),
            _ => None,
        };
        if self.drag.is_some() {
            unsafe {
                SetCapture(self.hwnd);
            }
        }
    }
    fn motion(&mut self, p: POINT) {
        let mut screen = p;
        unsafe {
            ClientToScreen(self.hwnd, &mut screen);
        }
        if matches!(self.drag, Some(Drag::Resize { .. })) {
            self.resize(screen.x);
            return;
        }
        let target = self.target(p);
        let threshold = self.d(5);
        let region = self.d(14);
        let h = self.height;
        match self.drag.as_mut() {
            Some(Drag::Move {
                start,
                origin,
                active,
            }) => {
                let (dx, dy) = (screen.x - start.x, screen.y - start.y);
                *active |= dx.abs().max(dy.abs()) >= threshold;
                if !*active {
                    return;
                }
                let work = monitor_work(screen);
                self.origin = POINT {
                    x: (origin.x + dx).clamp(work.left, (work.right - self.width).max(work.left)),
                    y: (origin.y + dy).clamp(work.top, (work.bottom - self.height).max(work.top)),
                };
                unsafe {
                    SetWindowPos(
                        self.hwnd,
                        HWND_TOPMOST,
                        self.origin.x,
                        self.origin.y,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOSIZE,
                    );
                }
                self.position_edit();
            }
            Some(Drag::Chat {
                start,
                active,
                target: prior,
                point,
                ..
            }) => {
                let first = !*active;
                *active |= (screen.x - start.x).abs().max((screen.y - start.y).abs()) >= threshold;
                *point = p;
                if *active {
                    let changed = *prior != target;
                    *prior = target;
                    let edge = p.x >= 0 && p.x < self.width && (p.y < region || p.y > h - region);
                    unsafe {
                        if edge && self.max_scroll > 0 {
                            SetTimer(self.hwnd, EDGE_TIMER, 90, None);
                        } else {
                            KillTimer(self.hwnd, EDGE_TIMER);
                        }
                    }
                    set_cursor(if target.is_some() {
                        IDC_HAND
                    } else {
                        IDC_SIZEALL
                    });
                    if first || changed {
                        self.render();
                    }
                }
            }
            _ => {
                let n = self.hit(p);
                if n != self.hover {
                    self.hover = n;
                    self.render();
                }
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: self.hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    TrackMouseEvent(&mut track);
                }
            }
        }
    }
    fn release(&mut self, p: POINT) {
        if matches!(self.drag, Some(Drag::Move { .. })) {
            self.motion(p);
        }
        let state = self.drag.take();
        unsafe {
            KillTimer(self.hwnd, EDGE_TIMER);
            if GetCapture() == self.hwnd {
                ReleaseCapture();
            }
        }
        let hit = self.hit(p);
        match state {
            Some(Drag::Resize {
                original_width,
                origin,
                ..
            }) => {
                if self.state.width != original_width || self.origin.x != origin.x {
                    let pos = self.actual_position();
                    self.state.position = Some((pos.x, pos.y));
                    self.persist();
                }
            }
            Some(Drag::Move { active: true, .. }) => {
                self.state.position = Some((self.origin.x, self.origin.y));
                self.persist();
            }
            Some(Drag::Move { active: false, .. }) if hit == Hit::Grip => {
                self.hide();
                return;
            }
            Some(Drag::Chat {
                id, active: true, ..
            }) => {
                if let Some(t) = self.target(p) {
                    let conversation = self
                        .feed
                        .iter()
                        .chain(self.state.todos.iter().flat_map(|t| &t.attached))
                        .find(|x| x.id == id)
                        .cloned();
                    if let Some(c) = conversation
                        && self.state.attach(t, c)
                    {
                        self.persist();
                    }
                }
            }
            Some(Drag::Chat {
                id,
                active: false,
                began_on_dot: true,
                ..
            }) => {
                if matches!(&hit,Hit::Chat(Some(_),candidate,true) if *candidate==id)
                    && self.state.detach(&id)
                {
                    self.persist();
                }
            }
            Some(Drag::Chat {
                id,
                active: false,
                began_on_dot: false,
                ..
            }) => {
                if matches!(&hit, Hit::Chat(_, candidate, false) if *candidate == id)
                    && let Some(chat) = self
                        .feed
                        .iter()
                        .chain(self.state.todos.iter().flat_map(|t| &t.attached))
                        .find(|chat| chat.id == id)
                        .cloned()
                    && self.state.acknowledge(&chat)
                {
                    self.persist();
                }
            }
            Some(Drag::Click(initial)) if initial == hit => match hit {
                Hit::Plus => {
                    if let Some(d) = &self.draft
                        && d.todo.is_none()
                    {
                        d.input.focus();
                    } else {
                        self.start_draft(None, None);
                    }
                }
                Hit::Edit => {
                    if let Some(d) = &self.draft {
                        d.input.focus();
                        d.input.click(p.x);
                    }
                    self.restart_caret();
                }
                Hit::Todo(id) => self.start_draft(Some(id), Some(p.x)),
                Hit::Trash(id) => {
                    self.finish_draft(false);
                    if self.state.archive(id) {
                        self.persist();
                    }
                }
                _ => {}
            },
            _ => {}
        }
        self.hover = self.hit(p);
        self.render();
    }
    fn start_draft(&mut self, todo: Option<u64>, mouse_x: Option<i32>) {
        self.finish_draft(false);
        let text = match todo {
            Some(id) => match self.state.todos.iter().find(|t| t.id == id) {
                Some(t) => t.text.as_str(),
                None => return,
            },
            None => "",
        };
        let Some(input) = Input::new(self.hwnd, self.instance, text) else {
            return;
        };
        if todo.is_none() {
            self.scroll = 0;
        }
        self.draft = Some(Draft {
            todo,
            input,
            caret_visible: true,
        });
        self.layout();
        self.position_edit();
        if let Some(d) = &self.draft {
            d.input.focus();
        }
        self.render();
        if let Some(d) = &self.draft
            && let Some(x) = mouse_x
        {
            d.input.click(x);
        }
        self.restart_caret();
    }
    fn restart_caret(&mut self) {
        if let Some(d) = &mut self.draft {
            unsafe {
                KillTimer(self.hwnd, CARET_TIMER);
                let interval = GetCaretBlinkTime();
                if GetFocus() == d.input.handle && interval > 0 && interval != u32::MAX {
                    SetTimer(self.hwnd, CARET_TIMER, interval, None);
                }
            }
            d.caret_visible = true;
            self.render();
        }
    }
    fn finish_draft(&mut self, commit: bool) {
        if let Some(d) = self.draft.take() {
            unsafe {
                KillTimer(self.hwnd, CARET_TIMER);
            }
            if commit {
                let text = d.input.text();
                let changed = if let Some(id) = d.todo {
                    self.state.rename(id, &text)
                } else {
                    self.state.add(&text)
                };
                if changed {
                    self.persist();
                }
            }
            drop(d);
            self.render();
        }
    }
    fn hide(&mut self) {
        self.hidden = true;
        self.hover = Hit::None;
        self.drag = None;
        unsafe {
            KillTimer(self.hwnd, EDGE_TIMER);
            if GetCapture() == self.hwnd {
                ReleaseCapture();
            }
        }
        self.finish_draft(false);
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
        }
    }
    fn reveal(&mut self) {
        if !self.hidden {
            return;
        }
        self.hidden = false;
        self.render();
        unsafe {
            ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }
    fn on_feed(&mut self) {
        let update = self
            .pending
            .lock()
            .ok()
            .map(|mut slot| std::mem::take(&mut *slot));
        if let Some(update) = update {
            if let Some(feed) = update.snapshot {
                if self.state.refresh(&feed) {
                    self.persist();
                }
                self.feed = feed;
            }
            if self.hidden && update.wake {
                self.reveal();
            } else {
                self.render();
            }
        }
    }
    fn scroll_by(&mut self, by: i32) {
        if self.draft.is_some() {
            return;
        }
        let limit = (self.scroll + by).clamp(0, self.max_scroll);
        if limit == self.scroll {
            return;
        }
        self.scroll = limit;
        let cursor = match self.drag.as_ref() {
            Some(Drag::Chat {
                active: true,
                point,
                ..
            }) => Some(*point),
            _ => None,
        };
        if let Some(p) = cursor {
            let target = self.target(p);
            if let Some(Drag::Chat { target: t, .. }) = &mut self.drag {
                *t = target;
            }
        }
        self.render();
    }
    fn notify(&self, op: u32) -> bool {
        let mut d = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: self.tray_icon,
            ..NOTIFYICONDATAW::default()
        };
        let label = wide("桌面待办 · 单击显示");
        d.szTip[..label.len()].copy_from_slice(&label);
        unsafe { Shell_NotifyIconW(op, &d) != 0 }
    }
}

fn trash(c: &mut Canvas, x: i32, y: i32, s: i32, p: Ink) {
    let s = s.max(1);
    c.rect(x - 6 * s, y - 4 * s, 12 * s, s, p);
    c.rect(x - 2 * s, y - 6 * s, 4 * s, s, p);
    c.rect(x - 4 * s, y - 2 * s, s, 7 * s, p);
    c.rect(x + 3 * s, y - 2 * s, s, 7 * s, p);
    c.rect(x - 3 * s, y + 5 * s, 6 * s, s, p);
    c.rect(x - s, y - s, s, 5 * s, p);
    c.rect(x + s, y - s, s, 5 * s, p);
}
fn popup(hwnd: HWND, p: POINT, tray: bool) -> u32 {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        if tray {
            AppendMenuW(menu, MF_STRING, 3, windows_sys::core::w!("显示看板"));
            AppendMenuW(menu, MF_STRING, 4, windows_sys::core::w!("退出"));
        } else {
            AppendMenuW(menu, MF_STRING, 1, windows_sys::core::w!("设置"));
            AppendMenuW(menu, MF_STRING, 2, windows_sys::core::w!("归档待办"));
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, 4, windows_sys::core::w!("退出程序"));
        }
        SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            p.x,
            p.y,
            0,
            hwnd,
            null(),
        ) as u32;
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        chosen
    }
}
fn menu_dispatch(hwnd: HWND, p: POINT, tray: bool) {
    with(|a| a.finish_draft(false));
    match popup(hwnd, p, tray) {
        x @ (1 | 2) => {
            if let Some((instance, state)) = with(|a| (a.instance, a.state.clone())) {
                dialog::open(hwnd, instance, &state, x == 2);
            }
        }
        3 => {
            with(App::reveal);
        }
        4 => unsafe {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        },
        _ => {}
    }
}
unsafe extern "system" fn board_proc(hwnd: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_CLOSE => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                with(|a| {
                    a.notify(NIM_DELETE);
                });
                PostQuitMessage(0);
                0
            }
            WM_ERASEBKGND => 1,
            WM_MOUSEACTIVATE => MA_NOACTIVATE as isize,
            WM_CONTEXTMENU => {
                let p = if l == -1 {
                    let mut p = POINT::default();
                    GetCursorPos(&mut p);
                    p
                } else {
                    point(l)
                };
                menu_dispatch(hwnd, p, false);
                0
            }
            WM_TRAY => {
                match l as u32 & 0xffff {
                    WM_LBUTTONUP => {
                        with(App::reveal);
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => {
                        let mut p = POINT::default();
                        GetCursorPos(&mut p);
                        menu_dispatch(hwnd, p, true);
                    }
                    _ => {}
                }
                0
            }
            WM_FEED => {
                with(App::on_feed);
                0
            }
            input::WM_FINISH | input::WM_INPUT_CHANGED => {
                with(|a| {
                    if a.draft
                        .as_ref()
                        .is_some_and(|d| d.input.handle as isize == l)
                    {
                        if m == input::WM_FINISH {
                            a.finish_draft(w != 0);
                        } else {
                            a.restart_caret();
                        }
                    }
                });
                0
            }
            WM_REDRAW => {
                with(App::render);
                0
            }
            WM_REPORT => {
                if let Some(Some(err)) = with(|a| a.error.take()) {
                    MessageBoxW(
                        hwnd,
                        wide(&err).as_ptr(),
                        windows_sys::core::w!("桌面待办"),
                        MB_OK | MB_ICONERROR,
                    );
                }
                0
            }
            dialog::WM_RESTORE => {
                with(|a| {
                    if a.state.restore(w as u64) {
                        a.scroll = 0;
                        a.persist();
                        a.render();
                    }
                });
                0
            }
            dialog::WM_THEME => {
                with(|a| {
                    a.state.theme = if w == 0 {
                        Theme::Glass
                    } else {
                        Theme::Graphite
                    };
                    a.persist();
                    a.render();
                });
                0
            }
            dialog::WM_TYPOGRAPHY => {
                with(|a| {
                    let next = Typography::new(w as i32, l as i32);
                    if next != a.state.typography {
                        a.state.typography = next;
                        a.persist();
                        a.render();
                    }
                });
                0
            }
            WM_MBUTTONUP => {
                with(App::hide);
                0
            }
            WM_LBUTTONDOWN => {
                with(|a| a.begin(point(l)));
                0
            }
            WM_LBUTTONUP => {
                with(|a| a.release(point(l)));
                0
            }
            WM_MOUSEMOVE => {
                with(|a| a.motion(point(l)));
                0
            }
            LEAVE => {
                with(|a| {
                    if a.drag.is_none() {
                        a.hover = Hit::None;
                        a.render();
                    }
                });
                0
            }
            WM_CAPTURECHANGED => {
                with(|a| {
                    if let Some(drag) = a.drag.take() {
                        if let Drag::Resize {
                            origin,
                            original_width,
                            ..
                        } = drag
                        {
                            a.origin = origin;
                            a.state.width = original_width;
                        }
                        KillTimer(hwnd, EDGE_TIMER);
                        a.render();
                    }
                });
                0
            }
            WM_MOUSEWHEEL => {
                let delta = ((w >> 16) as u16 as i16) as i32;
                with(|a| a.scroll_by(-delta * a.d(52) / 120));
                0
            }
            WM_TIMER if w == CARET_TIMER => {
                with(|a| {
                    if let Some(d) = &mut a.draft
                        && GetFocus() == d.input.handle
                    {
                        d.caret_visible = !d.caret_visible;
                        a.render();
                    } else {
                        KillTimer(hwnd, CARET_TIMER);
                    }
                });
                0
            }
            WM_TIMER if w == EDGE_TIMER => {
                with(|a| {
                    let edge = a.d(14);
                    let step = a.d(15);
                    if let Some(Drag::Chat {
                        active: true,
                        point,
                        ..
                    }) = a.drag.as_ref()
                    {
                        let d = if point.y < edge {
                            -step
                        } else if point.y > a.height - edge {
                            step
                        } else {
                            0
                        };
                        if d != 0 {
                            a.scroll_by(d);
                        }
                    }
                });
                0
            }
            WM_SETCURSOR => {
                let custom = with(|a| {
                    let mut p = POINT::default();
                    GetCursorPos(&mut p);
                    ScreenToClient(hwnd, &mut p);
                    match if matches!(a.drag, Some(Drag::Resize { .. })) {
                        Hit::Resize(false)
                    } else {
                        a.hit(p)
                    } {
                        Hit::Grip => {
                            set_cursor(IDC_SIZEALL);
                            true
                        }
                        Hit::Resize(_) => {
                            set_cursor(IDC_SIZEWE);
                            true
                        }
                        Hit::Edit | Hit::Todo(_) => {
                            set_cursor(IDC_IBEAM);
                            true
                        }
                        Hit::Plus | Hit::Trash(_) | Hit::Chat(_, _, _) => {
                            set_cursor(IDC_HAND);
                            true
                        }
                        _ => false,
                    }
                })
                .unwrap_or(false);
                if custom {
                    1
                } else {
                    DefWindowProcW(hwnd, m, w, l)
                }
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
                PostMessageW(hwnd, WM_REDRAW, 0, 0);
                0
            }
            _ => {
                if with(|a| {
                    if a.tray_created == m {
                        a.notify(NIM_ADD);
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false)
                {
                    0
                } else {
                    DefWindowProcW(hwnd, m, w, l)
                }
            }
        }
    }
}

struct SmallIcon(HICON);
impl Drop for SmallIcon {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { DestroyIcon(self.0) };
        }
    }
}

fn register(instance: HINSTANCE, large: HICON, small: HICON) -> bool {
    let wnd = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(board_proc),
        hInstance: instance,
        hIcon: large,
        hIconSm: small,
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        lpszClassName: CLASS,
        ..WNDCLASSEXW::default()
    };
    unsafe { RegisterClassExW(&wnd) != 0 }
}

pub fn run() -> io::Result<()> {
    let path = if let Some(dir) = std::env::var_os("TODO_BOARD_DATA_DIR").filter(|x| !x.is_empty())
    {
        PathBuf::from(dir).join("state.json")
    } else {
        model::state_path()?
    };
    let mutex_name = if std::env::var_os("TODO_BOARD_DATA_DIR").is_some() {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        path.hash(&mut h);
        format!("Local\\TodoBoard.V1.{}", h.finish())
    } else {
        "Local\\TodoBoard.V1".to_owned()
    };
    let name = wide(&mutex_name);
    let singleton = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    if singleton.is_null() {
        return Err(io::Error::last_os_error());
    }
    struct Close(HANDLE);
    impl Drop for Close {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    let is_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let _lock = Close(singleton);
    if is_running {
        let existing = unsafe { FindWindowW(CLASS, null()) };
        if !existing.is_null() {
            unsafe {
                PostMessageW(existing, WM_TRAY, 0, WM_LBUTTONUP as isize);
            }
        }
        return Ok(());
    }
    let state = State::load(&path).map_err(|e| {
        io::Error::other(format!(
            "无法读取待办数据；原文件未被覆盖。\n{}\n{e}",
            path.display()
        ))
    })?;
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let instance = unsafe { GetModuleHandleW(null()) };
    let large_icon = unsafe { LoadIconW(instance, APP_ICON) };
    let large_icon = if large_icon.is_null() {
        unsafe { LoadIconW(null_mut(), IDI_APPLICATION) }
    } else {
        large_icon
    };
    let small_icon = SmallIcon(unsafe {
        LoadImageW(
            instance,
            APP_ICON,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            0,
        )
    });
    let tray_icon = if small_icon.0.is_null() {
        large_icon
    } else {
        small_icon.0
    };
    if !register(instance, large_icon, tray_icon)
        || !input::register(instance)
        || !dialog::register(instance)
    {
        return Err(io::Error::last_os_error());
    }
    let primary = monitor_work(POINT { x: 0, y: 0 });
    let (x, y) = state
        .position
        .unwrap_or((primary.right - 358, primary.top + 45));
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TOPMOST,
            CLASS,
            windows_sys::core::w!("桌面待办"),
            WS_POPUP,
            x,
            y,
            1,
            1,
            null_mut(),
            null_mut(),
            instance,
            null(),
        )
    };
    if hwnd.is_null() {
        return Err(io::Error::last_os_error());
    }
    let tray_created = unsafe { RegisterWindowMessageW(windows_sys::core::w!("TaskbarCreated")) };
    let pending = Arc::new(Mutex::new(Pending::default()));
    APP.with(|slot| {
        *slot.borrow_mut() = Some(App {
            hwnd,
            instance,
            path,
            state,
            feed: vec![],
            pending: pending.clone(),
            rows: vec![],
            hover: Hit::None,
            drag: None,
            draft: None,
            scroll: 0,
            max_scroll: 0,
            dpi: 96,
            width: 1,
            height: 1,
            hidden: true,
            origin: POINT { x, y },
            tray_created,
            tray_icon,
            error: None,
        })
    });
    let tray = with(|a| a.notify(NIM_ADD)).unwrap_or_default();
    if !tray {
        unsafe {
            PostMessageW(hwnd, WM_REPORT, 0, 0);
        }
        with(|a| a.error = Some("系统托盘暂不可用。若隐藏看板，可重新运行程序来显示。".to_owned()));
    }
    with(App::reveal);
    worker::start(hwnd, WM_FEED, pending);
    let mut msg = MSG::default();
    loop {
        match unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } {
            -1 => return Err(io::Error::last_os_error()),
            0 => return Ok(()),
            _ => {
                if !dialog::handle_dialog_key(&msg) {
                    unsafe {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        }
    }
}
