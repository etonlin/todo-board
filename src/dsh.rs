//! Read-only observer of the DSH Desktop v4 session store. No DSH runtime is spawned.
use crate::{
    codex::{Conversation, Status, Update, epoch_ms},
    transcript::{Stamp, identity, walk_lines},
};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

const COMPRESSED: &str = "session.v4.jsonl.zstd";
const PLAIN: &str = "session.v4.jsonl";

pub fn default_home() -> PathBuf {
    if let Some(dir) = std::env::var_os("DSH_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".dsh")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    version: u32,
    id: &'a str,
    created_at: i64,
    #[serde(default)]
    delegation_depth: u32,
    origin: Option<&'a str>,
    is_seeded: bool,
}

#[derive(Deserialize)]
struct Event<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    seq: u64,
    time: i64,
    #[serde(borrow)]
    data: Option<&'a RawValue>,
}

#[derive(Default, Deserialize)]
struct Fields<'a> {
    turn: Option<u64>,
    title: Option<String>,
    id: Option<&'a str>,
    #[serde(borrow)]
    reason: Option<End<'a>>,
    inherited: Option<bool>,
}

#[derive(Deserialize)]
struct End<'a> {
    kind: &'a str,
}

#[derive(Clone, Default)]
struct Summary {
    id: String,
    created: i64,
    activity: i64,
    has_header: bool,
    seeded: bool,
    seed_ended: bool,
    seq: Option<u64>,
    title: String,
    turn: Option<u64>,
    open: bool,
    finished: bool,
    last_progress: i64,
    lifecycle: Option<u64>,
    approvals: HashSet<String>,
}

impl Summary {
    fn line(&mut self, offset: u64, line: &[u8], since: i64) -> Option<u64> {
        if !self.has_header {
            self.has_header = true;
            if offset == 0
                && let Ok(h) = serde_json::from_slice::<Header>(line)
                && h.kind == "session"
                && h.version == 4
                && h.delegation_depth == 0
                && h.origin != Some("subagent")
                && !h.id.is_empty()
                && h.id.len() <= 256
            {
                self.id = format!("dsh:{}", h.id);
                self.created = h.created_at;
                self.activity = h.created_at;
                self.seeded = h.is_seeded;
            }
            return None;
        }
        if self.id.is_empty() {
            return None;
        }
        let e = serde_json::from_slice::<Event>(line).ok()?;
        if self.seq.is_some_and(|last| e.seq <= last) {
            return None;
        }
        self.seq = Some(e.seq);
        if !matches!(
            e.kind,
            "session/title"
                | "session/end-seed"
                | "turn/start"
                | "turn/end"
                | "step/start"
                | "step/end"
                | "assistant/message"
                | "tool/call"
                | "tool/result"
                | "approval/asked"
                | "approval/decided"
        ) {
            return None;
        }
        let f = serde_json::from_str::<Fields>(e.data?.get()).ok()?;
        // A fork can inherit older tagged cuts. The child writes its own cut before
        // creating its header, but its live turn events are no older than the header.
        let live = !self.seeded || (self.seed_ended && e.time >= self.created);
        let fresh_edge = live && e.time >= since;
        match e.kind {
            "session/title" => {
                self.title = f
                    .title
                    .unwrap_or_default()
                    .trim()
                    .chars()
                    .take(256)
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect();
            }
            "session/end-seed" if f.inherited == Some(true) => {
                self.seed_ended = true;
                self.last_progress = 0;
            }
            "turn/start"
                if f.turn.is_some() && self.turn.is_none_or(|turn| f.turn > Some(turn)) =>
            {
                self.turn = f.turn;
                self.open = true;
                self.finished = false;
                self.approvals.clear();
                self.last_progress = if live { e.time } else { 0 };
                self.activity = self.activity.max(e.time);
                if live {
                    self.lifecycle = Some(e.seq);
                }
                return fresh_edge.then_some(e.seq);
            }
            "turn/end"
                if f.turn.is_some()
                    && (f.turn > self.turn || (f.turn == self.turn && self.open)) =>
            {
                self.turn = f.turn;
                self.open = false;
                self.approvals.clear();
                let reason = f.reason.map(|r| r.kind).unwrap_or_default();
                self.finished = reason == "completed";
                self.activity = self.activity.max(e.time);
                // `interrupted` and `forked` are synthetic closers, not live lifecycle edges.
                let real_end = matches!(
                    reason,
                    "completed" | "aborted" | "blocked" | "error" | "max-tokens"
                );
                if live && real_end {
                    self.lifecycle = Some(e.seq);
                }
                return (fresh_edge && real_end).then_some(e.seq);
            }
            "approval/asked" | "approval/decided" if self.open => {
                if let Some(id) = f.id {
                    if e.kind == "approval/asked" {
                        self.approvals.insert(id.to_owned());
                    } else {
                        self.approvals.remove(id);
                    }
                    self.progress(live, e.time);
                }
            }
            "step/start" | "step/end" | "assistant/message" | "tool/call" | "tool/result"
                if self.open && f.turn == self.turn =>
            {
                self.progress(live, e.time)
            }
            _ => {}
        }
        None
    }

    fn progress(&mut self, live: bool, time: i64) {
        if live {
            self.last_progress = self.last_progress.max(time);
        }
        self.activity = self.activity.max(time);
    }

    fn conversation(&self, since: i64) -> Option<Conversation> {
        // A materialized header alone is not a conversation task.
        if self.id.is_empty() || (self.turn.is_none() && self.title.is_empty()) {
            return None;
        }
        Some(Conversation {
            id: self.id.clone(),
            title: if self.title.is_empty() {
                "未命名对话".to_owned()
            } else {
                self.title.clone()
            },
            status: if self.open && self.last_progress >= since && self.approvals.is_empty() {
                Status::Running
            } else if self.finished {
                Status::Finished
            } else {
                Status::Unknown
            },
            activity: self.activity,
            lifecycle: self.lifecycle.map(|seq| seq.to_string()),
        })
    }
}

#[derive(Default)]
struct Log {
    stamp: Option<Stamp>,
    identity: Option<(u32, u64)>,
    offset: u64,
    summary: Summary,
}

impl Log {
    fn refresh(&mut self, path: &Path, since: i64) -> Option<u64> {
        let stamp = path.metadata().map(Stamp::from).ok()?;
        // A writer can repair a torn tail without changing length or the visible write time.
        if self.stamp.as_ref() == Some(&stamp)
            && (stamp.len == self.offset || (self.summary.has_header && self.summary.id.is_empty()))
        {
            return None;
        }
        let mut file = File::open(path).ok()?;
        let file_id = identity(&file);
        if self.stamp.as_ref().is_some_and(|old| {
            file_id != self.identity
                || (file_id.is_none() && old.created != stamp.created)
                || stamp.len < self.offset
                || (stamp.len == old.len && stamp.len == self.offset)
        }) {
            self.offset = 0;
            self.summary = Summary::default();
        }
        file.seek(SeekFrom::Start(self.offset)).ok()?;
        self.identity = file_id;
        let len = stamp.len;
        self.stamp = Some(stamp);
        if self.summary.has_header && self.summary.id.is_empty() {
            return None;
        }
        // Only consume bytes present at stat time. A later append is picked up by the next notification.
        let mut input = BufReader::with_capacity(64 * 1024, file.take(len - self.offset));
        let mut line = Vec::new();
        let mut edge = None;
        if path.file_name().is_some_and(|f| f == COMPRESSED) {
            while input.fill_buf().is_ok_and(|b| !b.is_empty()) {
                let Ok(mut decoder) = zstd::stream::read::Decoder::with_buffer(&mut input)
                    .map(zstd::stream::read::Decoder::single_frame)
                else {
                    break;
                };
                if decoder.window_log_max(26).is_err() {
                    break;
                }
                let mut decoded = BufReader::new(decoder);
                let mut next = self.summary.clone();
                let mut frame_edge = None;
                let result = walk_lines(&mut decoded, &mut line, |_, data| {
                    frame_edge = frame_edge.max(next.line(self.offset, data, since));
                });
                drop(decoded);
                // Commit a whole frame only after Zstandard verifies its checksum. A torn tail is
                // retried from this frame's start on the next write, without replaying earlier frames.
                if !matches!(result, Ok((_, true))) {
                    break;
                }
                let remaining = input.get_ref().limit() + input.buffer().len() as u64;
                let end = len - remaining;
                if end <= self.offset {
                    break;
                }
                self.offset = end;
                self.summary = next;
                edge = edge.max(frame_edge);
                if self.summary.has_header && self.summary.id.is_empty() {
                    break;
                }
            }
        } else {
            let start = self.offset;
            let _ = walk_lines(&mut input, &mut line, |bytes, data| {
                edge = edge.max(self.summary.line(start, data, since));
                self.offset = start + bytes;
            });
        }
        edge
    }
}

pub struct Monitor {
    root: PathBuf,
    since: i64,
    initial: bool,
    logs: BTreeMap<PathBuf, Log>,
    // A session may move between workspaces or switch between plain and compressed storage.
    seen: BTreeMap<String, u64>,
}

impl Monitor {
    pub fn new(home: PathBuf) -> Self {
        Self {
            root: home.join("sessions"),
            since: epoch_ms(),
            initial: true,
            logs: BTreeMap::new(),
            seen: BTreeMap::new(),
        }
    }

    pub fn poll(&mut self) -> Update {
        let mut paths = HashSet::new();
        let readable = match fs::read_dir(&self.root) {
            Ok(workspaces) => {
                let mut complete = true;
                for dir in directories(workspaces, &mut complete) {
                    let Ok(sessions) = fs::read_dir(dir) else {
                        complete = false;
                        continue;
                    };
                    for session in directories(sessions, &mut complete) {
                        // DSH encodes the physical directory name; the v4 header owns the ID.
                        for name in [COMPRESSED, PLAIN] {
                            let log = session.join(name);
                            if log.symlink_metadata().is_ok_and(|m| m.is_file()) {
                                paths.insert(log);
                                break;
                            }
                        }
                    }
                }
                complete
            }
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        };
        if readable {
            self.logs.retain(|path, _| paths.contains(path));
        }
        let mut wake = false;
        for path in paths {
            let log = self.logs.entry(path.clone()).or_default();
            if let Some(edge) = log.refresh(&path, self.since) {
                wake |= self.seen.get(&log.summary.id).is_none_or(|seq| edge > *seq);
            }
        }
        let mut unique = BTreeMap::<String, Conversation>::new();
        for log in self.logs.values() {
            if !log.summary.id.is_empty()
                && let Some(seq) = log.summary.seq
            {
                self.seen
                    .entry(log.summary.id.clone())
                    .and_modify(|seen| *seen = (*seen).max(seq))
                    .or_insert(seq);
            }
            if let Some(chat) = log.summary.conversation(self.since) {
                let row = unique
                    .entry(chat.id.clone())
                    .or_insert_with(|| chat.clone());
                if row.activity < chat.activity {
                    *row = chat;
                }
            }
        }
        let update = Update {
            conversations: unique.into_values().collect(),
            wake: !self.initial && wake,
        };
        self.initial = false;
        update
    }
}

fn directories(entries: fs::ReadDir, complete: &mut bool) -> Vec<PathBuf> {
    entries
        .filter_map(
            |entry| match entry.and_then(|e| Ok((e.file_type()?, e.path()))) {
                Ok((t, path)) if t.is_dir() => Some(path),
                Ok(_) => None,
                Err(_) => {
                    *complete = false;
                    None
                }
            },
        )
        .collect()
}

#[cfg(test)]
mod tests;
