#[cfg(windows)]
use crate::sqlite::Db;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Running,
    Finished,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conversation {
    pub id: String,
    pub title: String,
    pub status: Status,
    pub activity: i64,
    // Stable across progress updates (and across the JSONL and SQLite projections).
    #[serde(skip)]
    pub lifecycle: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Agent {
    Gpt,
    Dsh,
    Claude,
}

impl Conversation {
    pub fn agent(&self) -> Agent {
        if self.id.starts_with("dsh:") {
            Agent::Dsh
        } else if self.id.starts_with("claude:") {
            Agent::Claude
        } else {
            Agent::Gpt
        }
    }
}

#[derive(Debug)]
pub struct Update {
    pub conversations: Vec<Conversation>,
    pub wake: bool,
}

pub fn default_home() -> PathBuf {
    if let Some(dir) = std::env::var_os("CODEX_HOME").filter(|x| !x.is_empty()) {
        return PathBuf::from(dir);
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\"))
        .join(".codex")
}

pub(crate) fn epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn instant(v: i64) -> i64 {
    if (1..100_000_000_000).contains(&v) {
        v * 1000
    } else {
        v
    }
}

// Codex emits UTC RFC3339 text timestamps (or unix time at selected payload fields).
fn timestamp(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return Some(instant(n));
    }
    parse_timestamp(v.as_str()?)
}

pub(crate) fn parse_timestamp(s: &str) -> Option<i64> {
    let (date, time) = s.split_once('T')?;
    let (time, zone) = if let Some(t) = time.strip_suffix('Z') {
        (t, 0)
    } else {
        let (i, sign) = time.char_indices().find(|(_, c)| matches!(c, '+' | '-'))?;
        let (h, m) = time.get(i + 1..)?.split_once(':')?;
        (
            &time[..i],
            if sign == '+' { 1 } else { -1 }
                * (h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60),
        )
    };
    let mut d = date.split('-').map(|i| i.parse::<i64>().ok());
    let (mut yr, mo, day) = (d.next()??, d.next()??, d.next()??);
    if !(1..=9999).contains(&yr) || !(1..=12).contains(&mo) || !(1..=31).contains(&day) {
        return None;
    }
    yr -= i64::from(mo <= 2);
    let era = yr.div_euclid(400);
    let yo = yr - era * 400;
    let days = era * 146097 + yo * 365 + yo / 4 - yo / 100
        + (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5
        + day
        - 1
        - 719468;
    let mut t = time.split(':');
    let h = t.next()?.parse::<i64>().ok()?;
    let m = t.next()?.parse::<i64>().ok()?;
    let (sec, frac) = t
        .next()?
        .split_once('.')
        .unwrap_or_else(|| (time.rsplit(':').next().unwrap_or_default(), ""));
    let mut ms = 0;
    for (i, c) in frac.bytes().take(3).enumerate() {
        if !c.is_ascii_digit() {
            return None;
        }
        ms += i64::from(c - b'0') * [100, 10, 1][i];
    }
    Some((days * 86400 + h * 3600 + m * 60 + sec.parse::<i64>().ok()? - zone) * 1000 + ms)
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Phase {
    Active,
    Paused,
    Complete,
    Aborted,
}
impl Phase {
    fn terminal(self) -> bool {
        matches!(self, Self::Complete | Self::Aborted)
    }
}

#[derive(Debug, Clone)]
struct Turn {
    id: String,
    phase: Phase,
    started: i64,
    activity: i64,
    ended: i64,
    precise: bool,
}
impl Turn {
    fn status(&self, since: i64) -> Status {
        match self.phase {
            Phase::Active if self.activity >= since => Status::Running,
            Phase::Complete => Status::Finished,
            _ => Status::Unknown,
        }
    }
    fn anchor(&self) -> i64 {
        if self.started > 0 {
            self.started
        } else {
            self.activity
        }
    }
}

fn parse_event(v: &Value, current: &mut Option<Turn>) -> Option<(String, bool, i64)> {
    let p = &v["payload"];
    let when = timestamp(&v["timestamp"]).unwrap_or_default();
    let category = v["type"].as_str()?;
    let kind = p["type"].as_str().unwrap_or_default();
    let turn_id = p["turn_id"].as_str();
    if category == "event_msg" {
        let phase = match kind {
            "task_started" | "turn_started" => Some(Phase::Active),
            "task_complete" | "turn_completed" => Some(Phase::Complete),
            "turn_aborted" | "turn_interrupted" => Some(Phase::Aborted),
            "approval_requested"
            | "exec_approval_requested"
            | "patch_approval_requested"
            | "request_user_input"
            | "turn_paused" => Some(Phase::Paused),
            _ => None,
        };
        if let Some(phase) = phase {
            // Legacy events may omit a turn ID; don't let them override a different observed turn.
            let id = turn_id
                .map(str::to_owned)
                .or_else(|| current.as_ref().map(|t| t.id.clone()))?;
            let old = current.as_ref().filter(|t| t.id == id);
            if old.is_none() && current.as_ref().is_some_and(|t| when < t.anchor()) {
                return None;
            }
            if old.is_some_and(|t| t.phase.terminal() && !phase.terminal()) {
                return None;
            }
            let started = if phase == Phase::Active {
                timestamp(&p["started_at"]).unwrap_or(when)
            } else {
                old.map(|t| t.started)
                    .or_else(|| timestamp(&p["started_at"]))
                    .unwrap_or_default()
            };
            let ended = if phase.terminal() {
                timestamp(&p["completed_at"]).unwrap_or(when)
            } else {
                0
            };
            let time = when.max(started).max(ended);
            *current = Some(Turn {
                id: id.clone(),
                phase,
                started,
                activity: time,
                ended,
                precise: true,
            });
            return match phase {
                Phase::Active => Some((id, false, time)),
                p if p.terminal() => Some((id, true, time)),
                _ => None,
            };
        }
    }
    let progress = (category == "event_msg"
        && matches!(
            kind,
            "item_completed" | "item_started" | "approval_resolved" | "turn_resumed"
        ))
        || category == "token_usage_record";
    if progress
        && let Some(t) = current.as_mut()
        && turn_id == Some(t.id.as_str())
        && !t.phase.terminal()
        && when >= t.activity
    {
        t.activity = when;
        if t.phase != Phase::Paused || matches!(kind, "approval_resolved" | "turn_resumed") {
            t.phase = Phase::Active;
        }
    } else if progress
        && current.is_none()
        && let Some(id) = turn_id
    {
        // When only a tail is available, an item tied to a turn is evidence of progress.
        *current = Some(Turn {
            id: id.into(),
            phase: Phase::Active,
            started: 0,
            activity: when,
            ended: 0,
            precise: true,
        });
    }
    None
}

#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    len: u64,
    changed: SystemTime,
    created: Option<SystemTime>,
}
fn stamp(path: &Path) -> Option<Stamp> {
    let m = fs::metadata(path).ok()?;
    Some(Stamp {
        len: m.len(),
        changed: m.modified().ok()?,
        created: m.created().ok(),
    })
}
fn modified_ms(s: &Stamp) -> i64 {
    s.changed
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(Default)]
struct Log {
    stamp: Option<Stamp>,
    offset: u64,
    id: String,
    desktop: bool,
    turn: Option<Turn>,
}
fn is_desktop(origin: &str) -> bool {
    matches!(
        origin,
        "Codex Desktop" | "codex_work_desktop" | "codex_desktop"
    )
}
const TAIL: u64 = 2 * 1024 * 1024;

fn read_lines(
    reader: &mut impl BufRead,
    offset: &mut u64,
    mut line: impl FnMut(Value),
) -> std::io::Result<()> {
    // The writer can append an event over multiple writes; only consume complete lines.
    let mut buf = Vec::new();
    loop {
        let used = reader.read_until(b'\n', &mut buf)?;
        if used == 0 || buf.last() != Some(&b'\n') {
            break;
        }
        *offset += used as u64;
        if let Ok(value) = serde_json::from_slice(&buf) {
            line(value);
        }
        buf.clear();
    }
    Ok(())
}

impl Log {
    fn update(&mut self, path: &Path, stamp: Stamp) -> Option<Vec<(String, bool, i64)>> {
        if self.stamp.as_ref() == Some(&stamp) {
            return None;
        }
        let mut reader = BufReader::new(File::open(path).ok()?);
        let reset = self
            .stamp
            .as_ref()
            .is_none_or(|old| stamp.len < self.offset || stamp.created != old.created);
        if reset {
            self.turn = None;
            self.offset = 0;
            self.id.clear();
            self.desktop = false;
            let mut first = Vec::new();
            let read = reader.read_until(b'\n', &mut first).ok()?;
            if first.last() != Some(&b'\n') {
                return None;
            }
            let row = serde_json::from_slice::<Value>(&first).ok()?;
            if row["type"] != "session_meta" {
                return None;
            }
            let p = &row["payload"];
            self.id = p["id"].as_str()?.to_owned();
            self.desktop = is_desktop(p["originator"].as_str().unwrap_or_default())
                && !p["source"]
                    .as_object()
                    .is_some_and(|x| x.contains_key("subagent"))
                && !matches!(
                    p["thread_source"].as_str(),
                    Some("subagent" | "guardian_review")
                );
            self.offset = read as u64;
            if stamp.len.saturating_sub(self.offset) > TAIL {
                self.offset = stamp.len - TAIL;
                reader.seek(SeekFrom::Start(self.offset)).ok()?;
                let skip = reader.read_until(b'\n', &mut Vec::new()).ok()?;
                self.offset += skip as u64;
            }
        }
        let mut events = Vec::new();
        if self.desktop {
            reader.seek(SeekFrom::Start(self.offset)).ok()?;
            read_lines(&mut reader, &mut self.offset, |v| {
                if let Some(event) = parse_event(&v, &mut self.turn) {
                    events.push(event);
                }
            })
            .ok()?;
        }
        self.stamp = Some(stamp);
        Some(events)
    }
}

#[derive(Debug)]
struct Thread {
    title: String,
    activity: i64,
    archived: bool,
}

#[cfg(windows)]
struct CachedDb {
    path: PathBuf,
    handle: Option<Db>,
    version: Option<i64>,
    created: Option<SystemTime>,
}
#[cfg(windows)]
impl CachedDb {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            handle: None,
            version: None,
            created: None,
        }
    }
    fn changed(&mut self) -> Option<(&Db, i64)> {
        let meta = stamp(&self.path)?;
        if self.handle.is_none() || (self.created.is_some() && self.created != meta.created) {
            self.handle = Db::open(&self.path);
            self.version = None;
            self.created = meta.created;
        }
        let db = self.handle.as_ref()?;
        let version = db.data_version()?;
        (self.version != Some(version)).then_some((db, version))
    }
}

pub struct Monitor {
    home: PathBuf,
    since: i64,
    initial: bool,
    logs: HashMap<PathBuf, Log>,
    index_stamp: Option<Stamp>,
    titles: HashMap<String, String>,
    threads: HashMap<String, Thread>,
    projected: HashMap<String, Turn>,
    projected_progress: HashMap<String, (String, i64, i64)>,
    seen: HashMap<String, HashSet<(String, bool)>>,
    #[cfg(windows)]
    state_db: CachedDb,
    #[cfg(windows)]
    history_db: CachedDb,
}

impl Monitor {
    pub fn new(home: PathBuf) -> Self {
        Self {
            since: epoch_ms(),
            initial: true,
            #[cfg(windows)]
            state_db: CachedDb::new(home.join("state_5.sqlite")),
            #[cfg(windows)]
            history_db: CachedDb::new(home.join("thread_history_1.sqlite")),
            home,
            logs: HashMap::new(),
            index_stamp: None,
            titles: HashMap::new(),
            threads: HashMap::new(),
            projected: HashMap::new(),
            projected_progress: HashMap::new(),
            seen: HashMap::new(),
        }
    }

    #[cfg(windows)]
    fn databases(&mut self, fresh: &mut HashSet<(String, String, bool)>) {
        if let Some((db, ver)) = self.state_db.changed() {
            // The 'source' field is 'vscode' even for Desktop in this release. Filter by originator.
            let full = c"SELECT id, coalesce(nullif(name,''),nullif(title,''),''), coalesce(recency_at_ms,updated_at_ms,updated_at*1000,0), archived FROM threads WHERE originator IN ('Codex Desktop','codex_work_desktop','codex_desktop') AND source NOT LIKE '%subagent%' AND coalesce(thread_source,'') NOT IN ('subagent','guardian_review')";
            let compat = c"SELECT id, coalesce(title,''), coalesce(updated_at,0), archived FROM threads WHERE originator IN ('Codex Desktop','codex_work_desktop','codex_desktop') AND source NOT LIKE '%subagent%'";
            let map = |r: &crate::sqlite::Row| {
                Some((
                    r.text(0)?,
                    Thread {
                        title: r.text(1)?,
                        activity: instant(r.int(2)),
                        archived: r.int(3) != 0,
                    },
                ))
            };
            if let Some(rows) = db.query(full, map).or_else(|| db.query(compat, map)) {
                self.threads = rows.into_iter().collect();
                self.state_db.version = Some(ver);
            }
        }
        if let Some((db, ver)) = self.history_db.changed() {
            let sql = c"SELECT p.thread_id, t.turn_id, t.status, t.started_at, t.completed_at, p.next_rollout_ordinal FROM thread_history_projection_state AS p JOIN thread_turns AS t ON t.thread_id=p.thread_id AND t.rollout_ordinal=(SELECT rollout_ordinal FROM thread_turns WHERE thread_id=p.thread_id ORDER BY rollout_ordinal DESC LIMIT 1)";
            if let Some(rows) = db.query(sql, |r| {
                let phase = match r.text(2)?.as_str() {
                    "completed" | "failed" => Phase::Complete,
                    "interrupted" | "cancelled" => Phase::Aborted,
                    "inProgress" => Phase::Active,
                    _ => Phase::Paused,
                };
                let started = instant(r.int(3));
                let ended = instant(r.int(4));
                Some((
                    r.text(0)?,
                    Turn {
                        id: r.text(1)?,
                        phase,
                        started,
                        ended,
                        activity: started.max(ended),
                        precise: false,
                    },
                    r.int(5),
                ))
            }) {
                let now = epoch_ms();
                let starting_second = self.since / 1000 * 1000;
                let has_baseline = self.history_db.version.is_some();
                let mut next = HashMap::new();
                let mut progress = HashMap::new();
                for (id, mut turn, ordinal) in rows {
                    // A changed turn/terminal state observed after the first snapshot is enough
                    // to disambiguate timestamps in the same second as watcher startup.
                    let old = self.projected.get(&id).filter(|old| old.id == turn.id);
                    if has_baseline && turn.started == starting_second && old.is_none() {
                        fresh.insert((id.clone(), turn.id.clone(), false));
                        turn.activity = turn.activity.max(now);
                    }
                    if has_baseline
                        && turn.phase.terminal()
                        && turn.ended == starting_second
                        && old.is_none_or(|t| !t.phase.terminal() || t.ended == 0)
                    {
                        fresh.insert((id.clone(), turn.id.clone(), true));
                    }
                    if turn.phase == Phase::Active {
                        if let Some((old_id, old_ordinal, observed)) =
                            self.projected_progress.get(&id)
                            && *old_id == turn.id
                        {
                            turn.activity = turn.activity.max(if *old_ordinal < ordinal {
                                now
                            } else {
                                *observed
                            });
                        }
                        progress.insert(id.clone(), (turn.id.clone(), ordinal, turn.activity));
                    }
                    next.insert(id, turn);
                }
                self.projected = next;
                self.projected_progress = progress;
                self.history_db.version = Some(ver);
            }
        }
    }

    pub fn poll(&mut self) -> Update {
        let mut fresh = HashSet::new();
        #[cfg(windows)]
        self.databases(&mut fresh);
        let index = self.home.join("session_index.jsonl");
        let sm = stamp(&index);
        if sm != self.index_stamp
            && let Ok(file) = File::open(index)
        {
            let mut titles = HashMap::new();
            if read_lines(&mut BufReader::new(file), &mut 0, |r| {
                if let (Some(id), Some(title)) = (r["id"].as_str(), r["thread_name"].as_str())
                    && !title.trim().is_empty()
                {
                    titles.insert(id.into(), title.trim().to_owned());
                }
            })
            .is_ok()
            {
                self.titles = titles;
                self.index_stamp = sm;
            }
        }
        let mut retained = HashSet::new();
        let mut candidates = Vec::new();
        visit_rollouts(&self.home.join("sessions"), 0, &mut |path| {
            let Some(sm) = stamp(&path) else {
                return;
            };
            let row = self.logs.entry(path.clone()).or_default();
            if let Some(events) = row.update(&path, sm)
                && row.desktop
            {
                for (turn, end, ms) in events {
                    candidates.push((row.id.clone(), turn, end, ms, false));
                }
            }
            retained.insert(path);
        });
        self.logs.retain(|path, _| retained.contains(path));
        let mut latest = HashMap::<&str, (&Turn, i64)>::new();
        let mut desktop_ids: HashSet<&str> = self
            .threads
            .iter()
            .filter(|(_, t)| !t.archived)
            .map(|(id, _)| id.as_str())
            .collect();
        for log in self.logs.values().filter(|l| l.desktop) {
            if self.threads.get(&log.id).is_some_and(|t| t.archived) {
                continue;
            }
            desktop_ids.insert(&log.id);
            if let Some(turn) = &log.turn {
                insert_latest(
                    &mut latest,
                    &log.id,
                    turn,
                    log.stamp.as_ref().map(modified_ms).unwrap_or_default(),
                );
            }
        }
        for (id, turn) in &self.projected {
            if !desktop_ids.contains(id.as_str()) {
                continue;
            }
            insert_latest(&mut latest, id, turn, 0);
            if turn.started > 0 {
                candidates.push((id.clone(), turn.id.clone(), false, turn.started, true));
            }
            if turn.phase.terminal() && turn.ended > 0 {
                candidates.push((id.clone(), turn.id.clone(), true, turn.ended, true));
            }
        }
        let mut wake = false;
        for (id, turn, ended, ms, coarse) in candidates {
            if !desktop_ids.contains(id.as_str()) {
                continue;
            }
            // A projection timestamp in the startup second requires an observed change.
            let after_start =
                ms >= self.since || (coarse && fresh.contains(&(id.clone(), turn.clone(), ended)));
            let first_time = self.seen.entry(id).or_default().insert((turn, ended));
            wake |= !self.initial && after_start && first_time;
        }
        let mut conversations = Vec::with_capacity(desktop_ids.len());
        for id in desktop_ids {
            let thread = self.threads.get(id);
            let state = latest.get(id);
            let title = self
                .titles
                .get(id)
                .filter(|t| !t.is_empty())
                .or_else(|| thread.map(|t| &t.title).filter(|t| !t.is_empty()))
                .map(|t| t.replace(['\n', '\r', '\t'], " "))
                .unwrap_or_else(|| "未命名对话".to_owned());
            let activity = thread
                .map_or(0, |t| t.activity)
                .max(state.map_or(0, |(t, stamp)| t.activity.max(*stamp)));
            conversations.push(Conversation {
                id: id.to_owned(),
                title,
                activity,
                status: state.map_or(Status::Unknown, |(t, _)| t.status(self.since)),
                lifecycle: state.map(|(t, _)| format!("{}:{}", t.id, t.phase.terminal())),
            });
        }
        conversations.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        self.initial = false;
        Update {
            conversations,
            wake,
        }
    }
}

fn insert_latest<'a>(
    map: &mut HashMap<&'a str, (&'a Turn, i64)>,
    id: &'a str,
    next: &'a Turn,
    modified: i64,
) {
    let entry = map.entry(id).or_insert((next, modified));
    let (old, old_modified) = *entry;
    let replace = if next.id == old.id {
        if next.phase.terminal() != old.phase.terminal() {
            next.phase.terminal()
        } else if next.phase == Phase::Paused && next.precise {
            true
        } else if old.phase == Phase::Paused
            && old.precise
            && !next.precise
            && !next.phase.terminal()
        {
            false
        } else {
            (next.activity, next.precise) > (old.activity, old.precise)
        }
    } else {
        (next.anchor(), next.activity, next.precise) > (old.anchor(), old.activity, old.precise)
    };
    *entry = (if replace { next } else { old }, modified.max(old_modified));
}

fn visit_rollouts(path: &Path, depth: u8, f: &mut impl FnMut(PathBuf)) {
    if let Ok(entries) = fs::read_dir(path) {
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else {
                continue;
            };
            if kind.is_dir() && depth < 4 {
                visit_rollouts(&e.path(), depth + 1, f);
            } else if kind.is_file()
                && e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
            {
                f(e.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    fn append(file: &Path, value: Value) {
        writeln!(
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(file)
                .unwrap(),
            "{value}"
        )
        .unwrap();
    }
    fn event(now: i64, kind: &str, id: &str) -> Value {
        json!({"type":"event_msg","timestamp":now,"payload":{"type":kind,"turn_id":id}})
    }
    #[test]
    fn partial_lines_start_finish_and_watch_replay() {
        let temp = std::env::temp_dir().join(format!(
            "todo-board-log-{}-{}",
            std::process::id(),
            epoch_ms()
        ));
        let sessions = temp.join("sessions/2026/12/01");
        fs::create_dir_all(&sessions).unwrap();
        let path = sessions.join("rollout-test.jsonl");
        let now = epoch_ms();
        append(
            &path,
            json!({"type":"session_meta","payload":{"id":"a","source":"vscode","originator":"Codex Desktop"}}),
        );
        append(&path, event(now - 10000, "task_started", "old"));
        append(
            &temp.join("session_index.jsonl"),
            json!({"id":"a","thread_name":"实际标题"}),
        );
        let mut m = Monitor::new(temp.clone());
        let start = m.poll();
        assert!(!start.wake);
        assert_eq!(start.conversations[0].title, "实际标题");
        assert_eq!(start.conversations[0].status, Status::Unknown);
        append(&path, event(now + 10, "item_completed", "old"));
        let progress = m.poll();
        assert!(!progress.wake);
        assert_eq!(progress.conversations[0].status, Status::Running);
        let event_json = event(now + 20, "task_complete", "old").to_string();
        let mut handle = fs::OpenOptions::new().append(true).open(&path).unwrap();
        handle.write_all(event_json.as_bytes()).unwrap();
        drop(handle);
        assert!(!m.poll().wake);
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        let done = m.poll();
        assert!(done.wake);
        assert_eq!(done.conversations[0].status, Status::Finished);
        append(&path, event(now + 20, "task_complete", "old"));
        assert!(!m.poll().wake);
        append(&path, event(now + 30, "task_started", "new"));
        assert!(m.poll().wake);
        append(&path, event(now + 40, "approval_requested", "new"));
        let paused = m.poll();
        assert!(!paused.wake);
        assert_eq!(paused.conversations[0].status, Status::Unknown);
        append(&path, event(now + 50, "turn_aborted", "new"));
        let aborted = m.poll();
        assert!(aborted.wake);
        assert_eq!(aborted.conversations[0].status, Status::Unknown);
        drop(m);
        fs::remove_dir_all(temp).unwrap();
    }
    #[cfg(windows)]
    #[test]
    #[ignore = "opt-in read-only check of the local Codex installation"]
    fn installed_desktop_schema_reads() {
        let mut m = Monitor::new(default_home());
        let update = m.poll();
        println!(
            "Desktop threads: {}; projected turns: {}; JSONLs: {}; visible candidates: {}",
            m.threads.len(),
            m.projected.len(),
            m.logs.len(),
            update.conversations.len(),
        );
        assert!(!m.threads.is_empty(), "Desktop state snapshot not readable");
        assert!(!m.projected.is_empty(), "history projection not readable");
        assert!(!update.conversations.is_empty());
        assert!(!update.wake);
    }
    #[test]
    fn timestamps_keep_precision_and_offset() {
        assert_eq!(
            timestamp(&json!("1970-01-01T08:00:00.321+08:00")),
            Some(321)
        );
        assert_eq!(
            timestamp(&json!("2026-12-07T00:00:00Z")),
            Some(1796601600000)
        );
    }
}
