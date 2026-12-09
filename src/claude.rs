//! Read-only observer of local Claude Desktop Code transcripts.
use crate::{
    codex::{Conversation, Status, Update, epoch_ms, parse_timestamp},
    transcript::{Stamp, identity, walk_lines},
};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

const INITIAL_TAIL: u64 = 4 * 1024 * 1024;
const INITIAL_HEAD: u64 = 128 * 1024;
// An unclean stop or permission dialog is not consistently represented in the transcript.
const QUIET_MS: i64 = 15 * 60 * 1000;

pub fn default_home() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".claude")
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    session_id: Option<&'a str>,
    entrypoint: Option<&'a str>,
    timestamp: Option<&'a str>,
    subtype: Option<&'a str>,
    uuid: Option<&'a str>,
    prompt_id: Option<&'a str>,
    is_sidechain: Option<bool>,
    is_meta: Option<bool>,
    is_api_error_message: Option<bool>,
    prevented_continuation: Option<bool>,
    #[serde(rename = "sourceToolUseID", alias = "sourceToolUseId")]
    source_tool_use_id: Option<&'a str>,
    tool_use_result: Option<&'a RawValue>,
    #[serde(borrow)]
    custom_title: Option<Cow<'a, str>>,
    #[serde(rename = "aiTitle", borrow)]
    ai_title: Option<Cow<'a, str>>,
    #[serde(borrow)]
    message: Option<Message<'a>>,
}

#[derive(Deserialize)]
struct Message<'a> {
    role: Option<&'a str>,
    stop_reason: Option<&'a str>,
    content: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    text: Option<&'a RawValue>,
}

fn is_interrupt(raw: &RawValue) -> bool {
    matches!(
        raw.get(),
        "\"[Request interrupted by user]\"" | "\"[Request interrupted by user for tool use]\""
    )
}

fn transcript_id(path: &Path) -> Option<&str> {
    let s = path.file_stem()?.to_str()?;
    (path.extension()?.to_str()? == "jsonl"
        && s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        }))
    .then_some(s)
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Active,
    Complete,
    Interrupted,
}

#[derive(Default)]
struct Summary {
    desktop: bool,
    has_task: bool,
    phase: Phase,
    title: String,
    custom_title: bool,
    activity: i64,
    lifecycle: Option<String>,
}

impl Summary {
    // The file owns the session identity. Resumed/forked logs can carry full records from
    // several other sessions, including their own titles and even later-looking turn data.
    fn metadata(&mut self, id: &str, r: &Record<'_>) -> bool {
        if !r
            .session_id
            .is_some_and(|value| value.eq_ignore_ascii_case(id))
            || r.is_sidechain == Some(true)
        {
            return false;
        }
        self.desktop |= matches!(r.entrypoint, Some("claude-desktop" | "claude-desktop-3p"));
        let custom = r.kind == "custom-title";
        if let Some(title) = match r.kind {
            "custom-title" => r.custom_title.as_deref(),
            "ai-title" if !self.custom_title => r.ai_title.as_deref(),
            _ => None,
        }
        .map(str::trim)
        .filter(|title| !title.is_empty())
        {
            self.custom_title = custom;
            self.title = title
                .chars()
                .take(256)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
        }
        true
    }

    fn line(&mut self, id: &str, bytes: &[u8]) -> Option<(i64, String)> {
        let r = serde_json::from_slice::<Record<'_>>(bytes).ok()?;
        if !self.metadata(id, &r) {
            return None;
        }
        let at = parse_timestamp(r.timestamp?)?;
        if at <= 0 || at < self.activity {
            return None;
        }
        let key = |fallback: &str| r.uuid.or(r.prompt_id).unwrap_or(fallback).to_owned();
        let next = match r.kind {
            "user" => {
                let m = r.message?;
                if m.role != Some("user") {
                    return None;
                }
                let raw = m.content?;
                let blocks = raw
                    .get()
                    .starts_with('[')
                    .then(|| serde_json::from_str::<Vec<Block<'_>>>(raw.get()).ok())
                    .flatten();
                if is_interrupt(raw)
                    || blocks
                        .as_ref()
                        .is_some_and(|b| b.iter().any(|b| b.text.is_some_and(is_interrupt)))
                {
                    if self.phase == Phase::Active {
                        self.activity = at;
                        self.phase = Phase::Interrupted;
                    }
                    return None;
                }
                let tool_result = r.tool_use_result.is_some()
                    || r.source_tool_use_id.is_some()
                    || blocks
                        .as_ref()
                        .is_some_and(|b| b.iter().any(|b| b.kind == "tool_result"));
                if tool_result {
                    if self.phase == Phase::Active {
                        self.activity = at;
                    }
                    return None;
                }
                // Local commands and injected context are user-shaped too. Only real prompts
                // with their own prompt ID start a task.
                if r.is_meta == Some(true) || r.prompt_id.is_none() {
                    return None;
                }
                self.has_task = true;
                self.activity = at;
                self.phase = Phase::Active;
                let key = key("start");
                self.lifecycle = Some(format!("{at}:start:{key}"));
                return Some((at, key));
            }
            "assistant" => {
                let m = r.message?;
                if m.role != Some("assistant") || self.phase == Phase::Interrupted {
                    return None;
                }
                self.has_task = true;
                if r.is_api_error_message == Some(true)
                    || matches!(m.stop_reason, Some("max_tokens" | "refusal"))
                {
                    Phase::Interrupted
                } else if matches!(m.stop_reason, Some("end_turn" | "stop_sequence"))
                    && m.content
                        .and_then(|v| serde_json::from_str::<Vec<Block<'_>>>(v.get()).ok())
                        .is_some_and(|b| b.iter().any(|b| b.kind == "text"))
                {
                    Phase::Complete
                } else if self.phase != Phase::Complete {
                    Phase::Active
                } else {
                    return None;
                }
            }
            // A Stop hook can explicitly keep an otherwise completed turn running.
            "system" if self.has_task && r.subtype == Some("stop_hook_summary") => {
                match r.prevented_continuation {
                    Some(true) if self.phase == Phase::Complete => Phase::Active,
                    Some(false) if self.phase == Phase::Active => Phase::Complete,
                    _ => return None,
                }
            }
            _ => return None,
        };
        self.activity = at;
        let ended = self.phase != next && matches!(next, Phase::Complete | Phase::Interrupted);
        self.phase = next;
        ended.then(|| {
            let key = key("end");
            self.lifecycle = Some(format!("{at}:end:{key}"));
            (at, key)
        })
    }

    fn row(&self, id: &str, since: i64, now: i64) -> Option<Conversation> {
        (self.desktop && (self.has_task || !self.title.is_empty())).then(|| Conversation {
            id: format!("claude:{id}"),
            title: if self.title.is_empty() {
                format!("Claude Code · {}", &id[..8])
            } else {
                self.title.clone()
            },
            status: match self.phase {
                Phase::Complete => Status::Finished,
                Phase::Active
                    if self.activity >= since && now.saturating_sub(self.activity) < QUIET_MS =>
                {
                    Status::Running
                }
                _ => Status::Unknown,
            },
            activity: self.activity,
            lifecycle: self.lifecycle.clone(),
        })
    }
}

#[derive(Default)]
struct Log {
    stamp: Option<Stamp>,
    identity: Option<(u32, u64)>,
    offset: u64,
    discard_head: bool,
    summary: Summary,
}

impl Log {
    fn refresh(&mut self, path: &Path, id: &str, since: i64) -> Vec<(i64, String)> {
        let Ok(meta) = path.symlink_metadata() else {
            return Vec::new();
        };
        if !meta.is_file() {
            return Vec::new();
        }
        let stamp = Stamp::from(meta);
        if self.stamp.as_ref() == Some(&stamp) && self.offset == stamp.len {
            return Vec::new();
        }
        let Ok(mut file) = File::open(path) else {
            return Vec::new();
        };
        let file_id = identity(&file);
        if self.stamp.as_ref().is_none_or(|old| {
            file_id != self.identity
                || old.created != stamp.created
                || stamp.len < self.offset
                || (stamp.len == old.len && self.offset == stamp.len)
        }) {
            let start = stamp.len.saturating_sub(INITIAL_TAIL);
            self.summary = Summary::default();
            self.discard_head = false;
            if start > 0 {
                // Some versions only tag the origin or title near the start. Peek at a
                // bounded prefix without replaying old turn events, then inspect the tail.
                let head = (&mut file).take(start.min(INITIAL_HEAD));
                let _ = walk_lines(&mut BufReader::new(head), &mut Vec::new(), |_, body| {
                    if let Ok(record) = serde_json::from_slice::<Record<'_>>(body) {
                        self.summary.metadata(id, &record);
                    }
                });
                let mut previous = [0];
                if file
                    .seek(SeekFrom::Start(start - 1))
                    .and_then(|_| file.read_exact(&mut previous))
                    .is_err()
                {
                    return Vec::new();
                }
                self.discard_head = previous[0] != b'\n';
            }
            self.offset = start;
        }
        let start = self.offset;
        if file.seek(SeekFrom::Start(start)).is_err() {
            return Vec::new();
        }
        self.identity = file_id;
        let reader = &mut BufReader::with_capacity(64 * 1024, file.take(stamp.len - start));
        self.stamp = Some(stamp);
        let mut edges = Vec::new();
        let _ = walk_lines(reader, &mut Vec::new(), |read, body| {
            self.offset = start + read;
            if self.discard_head {
                self.discard_head = false;
            } else if let Some(edge) = self.summary.line(id, body).filter(|e| e.0 >= since) {
                edges.push(edge);
            }
        });
        edges
    }
}

#[derive(Default)]
struct Watermark {
    latest: i64,
    keys: Vec<String>,
}
impl Watermark {
    fn accept(&mut self, at: i64, key: String) -> bool {
        if at < self.latest || (at == self.latest && self.keys.contains(&key)) {
            return false;
        }
        if at > self.latest {
            self.latest = at;
            self.keys.clear();
        }
        self.keys.push(key);
        true
    }
}

pub struct Monitor {
    projects: PathBuf,
    since: i64,
    initial: bool,
    logs: HashMap<PathBuf, Log>,
    seen: HashMap<String, Watermark>,
}

impl Monitor {
    pub fn new(home: PathBuf) -> Self {
        Self {
            projects: home.join("projects"),
            since: epoch_ms(),
            initial: true,
            logs: HashMap::new(),
            seen: HashMap::new(),
        }
    }

    pub fn poll(&mut self) -> Update {
        let mut paths = Vec::new();
        let mut complete = true;
        match fs::read_dir(&self.projects) {
            Ok(projects) => {
                for dir in projects {
                    let Ok(dir) = dir else {
                        complete = false;
                        continue;
                    };
                    match dir.file_type() {
                        Ok(t) if !t.is_dir() => continue,
                        Err(_) => {
                            complete = false;
                            continue;
                        }
                        _ => {}
                    }
                    let Ok(files) = fs::read_dir(dir.path()) else {
                        complete = false;
                        continue;
                    };
                    for file in files {
                        let Ok(file) = file else {
                            complete = false;
                            continue;
                        };
                        let path = file.path();
                        match file.file_type() {
                            Ok(t) if t.is_file() && transcript_id(&path).is_some() => {
                                paths.push(path)
                            }
                            Err(_) => complete = false,
                            _ => {}
                        }
                    }
                }
            }
            Err(e) => complete = e.kind() == io::ErrorKind::NotFound,
        }
        paths.sort_unstable();
        if complete {
            self.logs
                .retain(|path, _| paths.binary_search(path).is_ok());
        }
        let now = epoch_ms();
        let mut wake = false;
        for path in paths {
            let id = transcript_id(&path)
                .expect("validated transcript basename")
                .to_ascii_lowercase();
            let log = self.logs.entry(path.clone()).or_default();
            let edges = log.refresh(&path, &id, self.since);
            if log.summary.desktop && !edges.is_empty() {
                let seen = self.seen.entry(id).or_default();
                for (at, key) in edges {
                    wake |= seen.accept(at, key);
                }
            }
        }
        let mut unique = BTreeMap::<String, Conversation>::new();
        for (path, log) in &self.logs {
            let Some(id) = transcript_id(path) else {
                continue;
            };
            if let Some(row) = log.summary.row(&id.to_ascii_lowercase(), self.since, now) {
                unique
                    .entry(row.id.clone())
                    .and_modify(|older| {
                        if (row.activity, &row.title) > (older.activity, &older.title) {
                            *older = row.clone()
                        }
                    })
                    .or_insert(row);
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

#[cfg(test)]
mod tests;
