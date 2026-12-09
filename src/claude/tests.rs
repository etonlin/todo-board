use super::*;
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::Write,
    sync::atomic::{AtomicU32, Ordering},
};

const ID: &str = "3aaa2b3c-1234-4444-9999-345678a0aaaa";
const OTHER: &str = "3aaa2b3c-1234-4444-9999-345678a0bbbb";
const T: i64 = 1_735_689_600_000;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "todo-claude-{}-{}-{}",
            std::process::id(),
            epoch_ms(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn path(&self, workspace: &str, id: &str) -> PathBuf {
        let p = self.0.join("projects").join(workspace);
        fs::create_dir_all(&p).unwrap();
        p.join(format!("{id}.jsonl"))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn line(data: Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(&data).unwrap();
    bytes.push(b'\n');
    bytes
}
fn append(path: &Path, data: &[u8]) {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap()
        .write_all(data)
        .unwrap();
}
fn record(id: &str, second: u8, kind: &str, fields: Value) -> Vec<u8> {
    let mut value = json!({"type": kind, "sessionId": id, "uuid": format!("row-{id}-{second}-{kind}"),
        "timestamp": format!("2025-01-01T00:00:{second:02}.001Z")});
    value
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    line(value)
}
fn prompt(id: &str, second: u8, entrypoint: &str) -> Vec<u8> {
    record(
        id,
        second,
        "user",
        json!({"entrypoint":entrypoint, "promptId":"human-1", "message":{"role":"user", "content":"not a title"}}),
    )
}

#[test]
fn lifecycle_uses_desktop_identity_not_body_or_replayed_sessions() {
    let mut s = Summary::default();
    let desktop = "claude-desktop-3p";
    let _ = s.line(ID, &prompt(OTHER, 35, desktop));
    assert!(!s.desktop);
    assert!(s.line(ID, &prompt(ID, 1, desktop)).is_some());
    assert_eq!(s.row(ID, T, T + 1500).unwrap().status, Status::Running);
    assert_eq!(
        s.row(ID, T + 2000, T + 2500).unwrap().status,
        Status::Unknown
    );
    assert_eq!(
        s.row(ID, T, T + QUIET_MS + 1500).unwrap().status,
        Status::Unknown
    );
    s.line(ID, &record(ID, 2, "assistant", json!({"message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"thinking"},{"type":"tool_use"}]}})));
    s.line(ID, &record(ID, 3, "user", json!({"promptId":"not-human","sourceToolUseID":"abc","message":{"role":"user","content":[{"type":"tool_result"}]}})));
    assert_eq!(s.row(ID, T, T + 3500).unwrap().status, Status::Running);
    s.line(
        ID,
        &record(
            ID,
            4,
            "system",
            json!({"subtype":"stop_hook_summary","preventedContinuation":true}),
        ),
    );
    assert_eq!(s.phase, Phase::Active);
    assert!(
        s.line(
            ID,
            &record(
                ID,
                5,
                "system",
                json!({"subtype":"stop_hook_summary","preventedContinuation":false})
            )
        )
        .is_some()
    );
    assert_eq!(s.row(ID, T, T + 5500).unwrap().status, Status::Finished);
    assert!(s.line(ID, &prompt(ID, 6, desktop)).is_some());
    s.line(ID, &record(ID, 7, "user", json!({"message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}})));
    assert_eq!(s.phase, Phase::Interrupted);
    assert_eq!(s.row(ID, T, T + 7500).unwrap().status, Status::Unknown);
    assert!(s.line(ID, &prompt(ID, 8, desktop)).is_some());
    assert!(s.line(ID, &record(ID, 9, "assistant", json!({"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"not kept"}]}}))).is_some());
    assert_eq!(s.phase, Phase::Complete);
    assert_eq!(
        s.row(ID, T, T + 9500).unwrap().title,
        "Claude Code · 3aaa2b3c"
    );
}

#[test]
fn partial_and_moved_transcripts_keep_one_identity_without_new_wakes() {
    let f = Fixture::new();
    let path = f.path("a", ID);
    append(&f.path("a", OTHER), &prompt(OTHER, 1, "cli"));
    append(&path, &prompt(ID, 1, "claude-desktop-3p"));
    append(
        &path,
        &line(json!({"type":"custom-title", "sessionId": ID, "customTitle":"初始标题"})),
    );
    let mut m = Monitor::new(f.0.clone());
    m.since = T - 1;
    let base = m.poll();
    assert!(!base.wake);
    assert_eq!(base.conversations.len(), 1);
    assert_eq!(base.conversations[0].title, "初始标题");
    let closing = record(
        ID,
        2,
        "system",
        json!({"subtype":"stop_hook_summary","preventedContinuation":false}),
    );
    let (partial, last) = closing.split_at(closing.len() - 1);
    append(&path, partial);
    assert!(!m.poll().wake);
    append(&path, last);
    let completed = m.poll();
    assert!(completed.wake);
    assert_eq!(completed.conversations[0].status, Status::Finished);
    let moved = f.path("b", ID);
    fs::rename(&path, &moved).unwrap();
    append(
        &moved,
        &line(json!({"type":"custom-title", "sessionId":ID, "customTitle":"修改后"})),
    );
    append(
        &moved,
        &line(json!({"type":"custom-title", "sessionId":OTHER, "customTitle":"不是当前会话"})),
    );
    append(
        &moved,
        &line(json!({"type":"ai-title", "sessionId":ID, "aiTitle":"不覆盖手改标题"})),
    );
    let after = m.poll();
    assert!(!after.wake);
    assert_eq!(after.conversations.len(), 1);
    assert_eq!(after.conversations[0].id, format!("claude:{ID}"));
    assert_eq!(after.conversations[0].title, "修改后");
}

#[test]
fn bounded_prefix_and_tail_keep_metadata_and_skip_oversized_rows() {
    let f = Fixture::new();
    let p = f.path("large", ID);
    append(&p, &prompt(ID, 1, "claude-desktop-3p"));
    append(
        &p,
        &line(json!({"type":"custom-title","sessionId":ID,"customTitle":"在文件头"})),
    );
    let mut excess = vec![b'x'; INITIAL_TAIL as usize + 100];
    excess.push(b'\n');
    append(&p, &excess);
    append(
        &p,
        &record(
            ID,
            2,
            "assistant",
            json!({"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text"}]}}),
        ),
    );
    let mut m = Monitor::new(f.0.clone());
    let rows = m.poll().conversations;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "在文件头");
    assert_eq!(rows[0].status, Status::Finished);
}

#[test]
#[ignore = "opt-in read-only check of the local Claude Desktop installation"]
fn installed_claude_schema_reads() {
    let mut monitor = Monitor::new(default_home());
    let result = monitor.poll();
    let named = result
        .conversations
        .iter()
        .filter(|c| !c.title.starts_with("Claude Code · "))
        .count();
    let finished = result
        .conversations
        .iter()
        .filter(|c| c.status == Status::Finished)
        .count();
    assert!(!result.wake);
    assert!(
        !result.conversations.is_empty(),
        "no Desktop Code conversations found"
    );
    assert!(named > 0, "no Claude titles detected");
    assert!(finished > 0, "no Claude completions detected");
    eprintln!(
        "Claude transcripts: {}; Desktop Code conversations: {}; named: {named}; finished: {finished}",
        monitor.logs.len(),
        result.conversations.len()
    );
}
