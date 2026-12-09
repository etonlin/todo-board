use crate::{
    claude,
    codex::{self, Conversation, Update},
    dsh,
};
use std::{
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*, Storage::FileSystem::*, System::Threading::WaitForMultipleObjects,
    UI::WindowsAndMessaging::PostMessageW,
};

#[derive(Default)]
pub struct Pending {
    pub snapshot: Option<Vec<Conversation>>,
    pub wake: bool,
}

struct Source {
    path: Vec<u16>,
    watch: HANDLE,
    poll: Box<dyn FnMut() -> Update>,
    due: Instant,
    queued: bool,
    rows: Vec<Conversation>,
}
impl Source {
    fn new(path: PathBuf, poll: impl FnMut() -> Update + 'static) -> Self {
        Self {
            path: path.as_os_str().encode_wide().chain([0]).collect(),
            watch: INVALID_HANDLE_VALUE,
            poll: Box::new(poll),
            due: Instant::now(),
            queued: false,
            rows: Vec::new(),
        }
    }
    fn subscribe(&mut self) {
        if self.watch == INVALID_HANDLE_VALUE {
            self.watch = unsafe {
                FindFirstChangeNotificationW(
                    self.path.as_ptr(),
                    1,
                    FILE_NOTIFY_CHANGE_FILE_NAME
                        | FILE_NOTIFY_CHANGE_DIR_NAME
                        | FILE_NOTIFY_CHANGE_LAST_WRITE
                        | FILE_NOTIFY_CHANGE_SIZE,
                )
            };
        }
    }
    fn close(&mut self) {
        if self.watch != INVALID_HANDLE_VALUE {
            unsafe {
                FindCloseChangeNotification(self.watch);
            }
            self.watch = INVALID_HANDLE_VALUE;
        }
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        self.close();
    }
}

pub fn start(hwnd: HWND, message: u32, pending: Arc<Mutex<Pending>>) {
    let window = hwnd as usize;
    thread::Builder::new()
        .name("conversation-monitor".into())
        .spawn(move || {
            let codex_home = codex::default_home();
            let dsh_home = dsh::default_home();
            let claude_home = claude::default_home();
            let mut codex = codex::Monitor::new(codex_home.clone());
            let mut dsh = dsh::Monitor::new(dsh_home.clone());
            let mut claude = claude::Monitor::new(claude_home.clone());
            let mut sources = [
                Source::new(codex_home, move || codex.poll()),
                Source::new(dsh_home.join("sessions"), move || dsh.poll()),
                Source::new(claude_home.join("projects"), move || claude.poll()),
            ];
            let mut first = true;
            loop {
                let mut changed = first;
                let mut wake = false;
                for source in &mut sources {
                    if Instant::now() < source.due {
                        continue;
                    }
                    // Subscribe before reading to cover writes racing the initial baseline.
                    source.subscribe();
                    let update = (source.poll)();
                    source.queued = false;
                    changed |= source.rows != update.conversations;
                    source.rows = update.conversations;
                    wake |= update.wake;
                    let interval = if source.watch == INVALID_HANDLE_VALUE {
                        3
                    } else {
                        15
                    };
                    source.due = Instant::now() + Duration::from_secs(interval);
                }
                first = false;
                if changed || wake {
                    if let Ok(mut slot) = pending.lock() {
                        slot.snapshot = Some(
                            sources
                                .iter()
                                .flat_map(|source| source.rows.iter().cloned())
                                .collect(),
                        );
                        slot.wake |= wake;
                    }
                    if unsafe { PostMessageW(window as HWND, message, 0, 0) } == 0 {
                        break;
                    }
                }
                let remaining = sources
                    .iter()
                    .map(|s| s.due.saturating_duration_since(Instant::now()))
                    .min()
                    .unwrap();
                let mut handles = [INVALID_HANDLE_VALUE; 3];
                let mut indexes = [0; 3];
                let mut count = 0;
                for (i, source) in sources.iter().enumerate() {
                    if source.watch != INVALID_HANDLE_VALUE && !source.queued {
                        handles[count] = source.watch;
                        indexes[count] = i;
                        count += 1;
                    }
                }
                if count == 0 {
                    thread::sleep(remaining);
                    continue;
                }
                let result = unsafe {
                    WaitForMultipleObjects(
                        count as u32,
                        handles.as_ptr(),
                        0,
                        remaining.as_millis().max(1) as u32,
                    )
                };
                match result {
                    WAIT_TIMEOUT => {}
                    r if r.wrapping_sub(WAIT_OBJECT_0) < count as u32 => {
                        let source = &mut sources[indexes[(result - WAIT_OBJECT_0) as usize]];
                        if unsafe { FindNextChangeNotification(source.watch) } == 0 {
                            source.close();
                        }
                        // Coalesce this source for 300 ms while still waiting on the other sources.
                        source.queued = true;
                        source.due = source.due.min(Instant::now() + Duration::from_millis(300));
                    }
                    _ => {
                        for source in &mut sources {
                            source.close();
                        }
                        thread::sleep(Duration::from_secs(1));
                    }
                }
            }
        })
        .expect("spawn conversation monitor");
}
