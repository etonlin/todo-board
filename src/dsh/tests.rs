use super::*;
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::Write,
    sync::atomic::{AtomicU32, Ordering},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "todo-dsh-{}-{}-{}",
            std::process::id(),
            epoch_ms(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn file(&self, id: &str, name: &str) -> PathBuf {
        let dir = self.0.join("sessions").join("ws").join(id);
        fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }
    fn monitor(&self) -> Monitor {
        let mut monitor = Monitor::new(self.0.clone());
        monitor.since = 100;
        monitor
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn row(data: Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(&data).unwrap();
    line.push(b'\n');
    line
}
fn header(id: &str) -> Vec<u8> {
    row(json!({"type":"session", "id":id, "version":4, "createdAt":20, "isSeeded":false}))
}
fn event(seq: u64, time: i64, kind: &str, data: Value) -> Vec<u8> {
    row(json!({"type":kind, "seq":seq, "time":time, "data":data}))
}
fn append(path: &Path, bytes: &[u8]) {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}
fn frame(bytes: &[u8]) -> Vec<u8> {
    let mut writer = zstd::stream::write::Encoder::new(Vec::new(), 1).unwrap();
    writer.include_checksum(true).unwrap();
    writer.write_all(bytes).unwrap();
    writer.finish().unwrap()
}
#[track_caller]
fn check(monitor: &mut Monitor, status: Status, wake: bool) {
    let result = monitor.poll();
    assert_eq!(result.wake, wake);
    assert_eq!(result.conversations.len(), 1);
    assert_eq!(result.conversations[0].id, "dsh:root");
    assert_eq!(result.conversations[0].title, "桌面对话");
    assert_eq!(result.conversations[0].status, status);
}

#[test]
fn checked_frames_approval_and_lifecycle_edges() {
    let fixture = Fixture::new();
    let root = fixture.file("root", COMPRESSED);
    let sub = fixture.file("sub", PLAIN);
    append(
        &sub,
        &row(
            json!({"type":"session", "id":"sub", "version":4, "createdAt":20, "origin":"subagent", "isSeeded":false}),
        ),
    );
    append(&sub, &event(1, 75, "turn/start", json!({"turn":1})));
    append(&root, &frame(&header("root")));
    let mut old = event(1, 70, "session/title", json!({"title":"桌面对话"}));
    old.extend(event(2, 75, "turn/start", json!({"turn":1})));
    append(&root, &frame(&old));
    let mut monitor = fixture.monitor();
    check(&mut monitor, Status::Unknown, false);
    append(
        &root,
        &frame(&event(3, 101, "step/start", json!({"turn":1,"step":1}))),
    );
    check(&mut monitor, Status::Running, false);
    append(
        &root,
        &frame(&event(4, 102, "approval/asked", json!({"id":"ask"}))),
    );
    check(&mut monitor, Status::Unknown, false);
    append(
        &root,
        &frame(&event(5, 103, "approval/decided", json!({"id":"ask"}))),
    );
    check(&mut monitor, Status::Running, false);

    let finish = frame(&event(
        6,
        104,
        "turn/end",
        json!({"turn":1,"reason":{"kind":"completed"}}),
    ));
    let cut = finish.len() - 2;
    append(&root, &finish[..cut]);
    check(&mut monitor, Status::Running, false);
    append(&root, &finish[cut..]);
    check(&mut monitor, Status::Finished, true);
    check(&mut monitor, Status::Finished, false);
    let mut corrupt = frame(&event(7, 105, "turn/start", json!({"turn":2})));
    *corrupt.last_mut().unwrap() ^= 1;
    append(&root, &corrupt);
    check(&mut monitor, Status::Finished, false);
    let file = OpenOptions::new().write(true).open(&root).unwrap();
    file.set_len(file.metadata().unwrap().len() - corrupt.len() as u64)
        .unwrap();
    drop(file);
    append(
        &root,
        &frame(&event(7, 105, "turn/start", json!({"turn":2}))),
    );
    // Simulate a filesystem whose visible timestamp did not change during the repair.
    monitor.logs.get_mut(&root).unwrap().stamp = Some(Stamp::from(root.metadata().unwrap()));
    check(&mut monitor, Status::Running, true);
    append(
        &root,
        &frame(&event(
            8,
            106,
            "turn/end",
            json!({"turn":2,"reason":{"kind":"aborted"}}),
        )),
    );
    check(&mut monitor, Status::Unknown, true);
}

#[test]
fn plain_partial_fork_history_and_session_move() {
    let fixture = Fixture::new();
    let root = fixture.file("root", PLAIN);
    let mut monitor = fixture.monitor();
    assert!(monitor.poll().conversations.is_empty());
    append(
        &root,
        &row(json!({"type":"session", "id":"root", "version":4, "createdAt":120, "isSeeded":true})),
    );
    append(
        &root,
        &event(1, 101, "session/end-seed", json!({"inherited":true})),
    );
    append(&root, &event(2, 103, "turn/start", json!({"turn":1})));
    append(
        &root,
        &event(3, 110, "session/title", json!({"title":"桌面对话"})),
    );
    check(&mut monitor, Status::Unknown, false);
    append(
        &root,
        &event(4, 119, "session/end-seed", json!({"inherited":true})),
    );
    append(
        &root,
        &event(
            5,
            122,
            "turn/end",
            json!({"turn":1,"reason":{"kind":"forked"}}),
        ),
    );
    check(&mut monitor, Status::Unknown, false);
    let start = event(6, 125, "turn/start", json!({"turn":2}));
    append(&root, &start[..start.len() - 1]);
    check(&mut monitor, Status::Unknown, false);
    append(&root, b"\n");
    check(&mut monitor, Status::Running, true);
    let new = fixture.file("moved", PLAIN);
    fs::rename(&root, new).unwrap();
    check(&mut monitor, Status::Running, false);
}

#[test]
#[ignore = "opt-in read-only check of the local DeepSeek Harness Desktop store"]
fn installed_dsh_schema_reads() {
    let mut monitor = Monitor::new(default_home());
    let update = monitor.poll();
    let root_logs = monitor
        .logs
        .values()
        .filter(|l| !l.summary.id.is_empty())
        .count();
    assert!(root_logs > 0 && !update.conversations.is_empty());
    assert!(!update.wake);
    assert!(
        update
            .conversations
            .iter()
            .any(|c| c.status == Status::Finished)
    );
    println!(
        "DSH v4: {} log files, {} readable top-level logs, {} conversations",
        monitor.logs.len(),
        root_logs,
        update.conversations.len()
    );
}
