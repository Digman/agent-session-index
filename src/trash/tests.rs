use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, RwLock};

use rusqlite::Connection;
use serde_json::json;

use super::*;
use crate::config::{Config, Paths};
use crate::index::Index;
use crate::sources::{build_sources, source_for};
use crate::sync::sync_agent;

const CLAUDE_ID: &str = "11111111-aaaa";
const CODEX_ID: &str = "th1";

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ctx: WorkerCtx,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut config = Config::default();
    for agent in Agent::ALL {
        config.agents.get_mut(&agent).unwrap().home = root.join(agent.as_str());
    }
    config.agents.get_mut(&Agent::Codex).unwrap().bin = root.join("fake-codex").to_string_lossy().into_owned();
    let paths = Paths { config_file: root.join("config.toml"), data_dir: root.join("data") };
    let ctx = WorkerCtx {
        index: Index::open(&paths.index_db()).unwrap(),
        sources: build_sources(&config),
        paths,
        config: Arc::new(RwLock::new(config)),
    };
    Env { _dir: dir, root, ctx }
}

impl Env {
    fn claude_file(&self) -> PathBuf {
        self.root.join("claude/projects/-work").join(format!("{CLAUDE_ID}.jsonl"))
    }

    fn claude_dir(&self) -> PathBuf {
        self.root.join("claude/projects/-work").join(CLAUDE_ID)
    }

    /// 写入一个带子代理目录的 Claude 会话并同步，返回索引中的指纹。
    fn claude_session(&mut self) -> String {
        let line = json!({"type":"user","cwd":"/work","timestamp":"2026-11-27T01:00:00Z","message":{"content":"你好"}});
        std::fs::create_dir_all(self.claude_dir().join("subagents")).unwrap();
        std::fs::write(self.claude_file(), format!("{line}\n")).unwrap();
        std::fs::write(self.claude_dir().join("subagents/agent-a.jsonl"), "{}\n").unwrap();
        self.sync(Agent::Claude);
        self.fingerprint(Agent::Claude, CLAUDE_ID)
    }

    fn sync(&mut self, agent: Agent) {
        let WorkerCtx { index, sources, .. } = &mut self.ctx;
        let r = sync_agent(index, source_for(sources, agent).unwrap(), &|_, _| {});
        assert!(r.errors.is_empty(), "{:?}", r.errors);
    }

    fn fingerprint(&self, agent: Agent, id: &str) -> String {
        self.ctx.index.get_session(agent, id).unwrap().unwrap().fingerprint
    }

    fn status(&self, agent: Agent, id: &str) -> Option<String> {
        self.ctx.index.get_session(agent, id).unwrap().map(|s| s.status)
    }

    fn entries(&self) -> Vec<PathBuf> {
        let Ok(rd) = std::fs::read_dir(self.ctx.paths.trash_dir()) else { return Vec::new() };
        let mut v: Vec<PathBuf> = rd.map(|e| e.unwrap().path()).collect();
        v.sort();
        v
    }

    /// 测试用 Codex：建最小 `state_5.sqlite` 与 rollout 文件，并生成替身 CLI。替身把参数写入日志并更新归档状态，
    /// 行为与 Codex CLI 0.172 一致：`delete` 不带 `--force` 时拒绝执行，没有 rollout 文件的线程 `archive` 失败。
    fn codex_session(&mut self, archived: bool) -> String {
        let home = self.root.join("codex");
        std::fs::create_dir_all(home.join("sessions")).unwrap();
        let rollout = home.join("sessions/rollout-th1.jsonl");
        std::fs::write(&rollout, "").unwrap();
        let db_path = home.join("state_5.sqlite");
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, created_at INTEGER NOT NULL,
               updated_at INTEGER NOT NULL, source TEXT NOT NULL, cwd TEXT NOT NULL, title TEXT NOT NULL,
               archived INTEGER NOT NULL DEFAULT 0, git_branch TEXT, first_user_message TEXT NOT NULL DEFAULT '',
               model TEXT, created_at_ms INTEGER, updated_at_ms INTEGER, preview TEXT NOT NULL DEFAULT '', name TEXT);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO threads (id, rollout_path, created_at, updated_at, source, cwd, title, archived, first_user_message)
             VALUES (?1, ?2, 1, 2, 'cli', '/work', '标题', ?3, '提问')",
            rusqlite::params![CODEX_ID, rollout.to_str().unwrap(), archived],
        )
        .unwrap();
        let log = self.root.join("codex.log");
        let stub = self.root.join("fake-codex");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{log}'\nfor id; do :; done\ncase \"$1\" in\n  archive) [ -f \"$(/usr/bin/sqlite3 '{db}' \"SELECT rollout_path FROM threads WHERE id='$id'\")\" ] || {{ echo 'Error: failed to archive session' >&2; exit 1; }}; v=1;;\n  unarchive) v=0;;\n  delete) [ \"$2\" = --force ] || {{ echo 'Error: cannot confirm session deletion without an interactive terminal; rerun with --force and a session UUID' >&2; exit 1; }}; /usr/bin/sqlite3 '{db}' \"DELETE FROM threads WHERE id='$id'\"; exit 0;;\nesac\n/usr/bin/sqlite3 '{db}' \"UPDATE threads SET archived=$v WHERE id='$id'\"\n",
                log = log.display(),
                db = db_path.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        self.sync(Agent::Codex);
        self.fingerprint(Agent::Codex, CODEX_ID)
    }

    fn codex_log(&self) -> String {
        std::fs::read_to_string(self.root.join("codex.log")).unwrap_or_default()
    }

    fn codex_archived(&self) -> Option<bool> {
        let db = Connection::open(self.root.join("codex/state_5.sqlite")).unwrap();
        db.query_row("SELECT archived FROM threads WHERE id = ?1", [CODEX_ID], |r| r.get(0)).ok()
    }
}

fn crash_at(target: Boundary) -> impl Fn(Boundary) -> Flow {
    move |b| if b == target { Flow::Crash } else { Flow::Continue }
}

#[test]
fn claude_trash_restore_purge_roundtrip() {
    let mut e = env();
    let fp = e.claude_session();
    let id = trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp).unwrap();
    let entry = e.ctx.paths.trash_dir().join(&id);
    assert!(!e.claude_file().exists() && !e.claude_dir().exists());
    assert!(entry.join("payload").join(format!("{CLAUDE_ID}.jsonl")).is_file());
    assert!(entry.join("payload").join(CLAUDE_ID).join("subagents/agent-a.jsonl").is_file());
    assert_eq!(read_manifest(&entry).unwrap().state, State::Trashed);
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_TRASHED));
    assert_eq!(e.ctx.index.trash_entries().unwrap()[0].state, "trashed");

    assert_eq!(restore(&mut e.ctx, &id).unwrap(), Agent::Claude);
    assert!(e.claude_file().is_file() && e.claude_dir().join("subagents/agent-a.jsonl").is_file());
    assert!(!entry.exists());
    assert!(e.ctx.index.trash_entries().unwrap().is_empty());
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_ACTIVE));

    let id = trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp).unwrap();
    purge(&mut e.ctx, &id).unwrap();
    assert!(e.entries().is_empty());
    assert!(!e.claude_file().exists());
    // 第一级删除只删原始数据，本工具保留文字记录，之后按“原始会话已不存在”处理。
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_MISSING));
    assert_eq!(e.ctx.index.indexed_messages(Agent::Claude, CLAUDE_ID).unwrap()[0].text(), "你好");
}

#[test]
fn purging_index_only_entry_removes_index_record() {
    let mut e = env();
    e.claude_session();
    std::fs::remove_dir_all(e.root.join("claude")).unwrap();
    e.sync(Agent::Claude);
    let fp = e.fingerprint(Agent::Claude, CLAUDE_ID);
    // 第二级删除：原始会话已不存在，彻底删除时删掉本工具中的记录。
    let id = trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp).unwrap();
    purge(&mut e.ctx, &id).unwrap();
    assert!(e.entries().is_empty());
    assert!(e.status(Agent::Claude, CLAUDE_ID).is_none());
    assert!(e.ctx.index.indexed_messages(Agent::Claude, CLAUDE_ID).unwrap().is_empty());
}

#[test]
fn gemini_moves_related_artifacts() {
    let mut e = env();
    let tmp = e.root.join("gemini/tmp/short");
    let sid = "0f0e8a52-3c41-4d0b-9e2c-6a1b2c3d4e5f";
    const SUB: &str = "5a5a5a5a-1b1b-4c4c-8d8d-9e9e9e9e9e9e";
    let chat = tmp.join("chats/session-2026-a.jsonl");
    let files = [
        chat.clone(),
        tmp.join(format!("chats/{sid}/{SUB}.jsonl")),
        tmp.join(format!("logs/session-{sid}.jsonl")),
        tmp.join(format!("tool-outputs/session-{sid}/out.txt")),
        tmp.join(format!("{sid}/state.json")),
        tmp.join(format!("logs/session-{SUB}.jsonl")),
    ];
    for f in &files {
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, "{}\n").unwrap();
    }
    std::fs::write(tmp.join(".project_root"), "/work").unwrap();
    std::fs::write(
        &chat,
        format!("{}\n{}\n", json!({"sessionId":sid,"projectHash":"h"}), json!({"id":"m1","type":"user","content":"x"})),
    )
    .unwrap();
    e.sync(Agent::Gemini);
    let fp = e.fingerprint(Agent::Gemini, sid);
    let id = trash_session(&mut e.ctx, Agent::Gemini, sid, &fp).unwrap();
    for f in &files {
        assert!(!f.exists(), "应已移入回收区：{}", f.display());
    }
    restore(&mut e.ctx, &id).unwrap();
    for f in &files {
        assert!(f.exists(), "应已还原：{}", f.display());
    }
}

#[test]
fn restore_refuses_existing_original() {
    let mut e = env();
    let fp = e.claude_session();
    let id = trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp).unwrap();
    std::fs::write(e.claude_file(), "新文件").unwrap();
    let err = restore(&mut e.ctx, &id).unwrap_err().to_string();
    assert!(err.contains("原路径已存在"), "{err}");
    let entry = e.ctx.paths.trash_dir().join(&id);
    assert_eq!(read_manifest(&entry).unwrap().state, State::Trashed);
    assert!(entry.join("payload").join(format!("{CLAUDE_ID}.jsonl")).exists());
    assert_eq!(std::fs::read_to_string(e.claude_file()).unwrap(), "新文件");
}

#[test]
fn fingerprint_mismatch_aborts() {
    let mut e = env();
    e.claude_session();
    let err = trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, "旧指纹").unwrap_err().to_string();
    assert!(err.contains("会话在确认后有更新"), "{err}");
    assert!(e.claude_file().exists());
    assert!(e.entries().is_empty());
}

#[test]
fn second_step_failure_rolls_back_first() {
    let mut e = env();
    let fp = e.claude_session();
    let dir = e.claude_dir();
    let hook = move |b: Boundary| {
        if b == Boundary::StepDone(0) {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        Flow::Continue
    };
    assert!(trash_with(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp, &hook).is_err());
    assert!(e.claude_file().is_file(), "第一步应已撤销");
    assert!(e.entries().is_empty());
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_ACTIVE));
}

/// 让移入在第二步失败且第一步无法撤销，返回条目目录。
fn into_needs_attention(e: &mut Env, fp: &str) -> PathBuf {
    let dir = e.claude_dir();
    let parked = e.root.join("parked");
    let file = e.claude_file();
    let hook = move |b: Boundary| {
        match b {
            Boundary::StepDone(0) => std::fs::rename(&dir, &parked).unwrap(),
            Boundary::BeforeRollback => std::fs::write(&file, "占位").unwrap(),
            _ => {}
        }
        Flow::Continue
    };
    assert!(trash_with(&mut e.ctx, Agent::Claude, CLAUDE_ID, fp, &hook).is_err());
    e.entries().pop().expect("应保留条目目录")
}

#[test]
fn rollback_failure_needs_attention() {
    let mut e = env();
    let fp = e.claude_session();
    let entry = into_needs_attention(&mut e, &fp);
    let m = read_manifest(&entry).unwrap();
    assert_eq!(m.state, State::NeedsAttention);
    assert!(m.error.is_some());
    assert!(entry.join("payload").join(format!("{CLAUDE_ID}.jsonl")).is_file(), "数据不得丢失");
    assert_eq!(e.ctx.index.trash_entries().unwrap()[0].state, "needs_attention");
}

#[test]
fn retry_uses_original_op() {
    let mut e = env();
    let fp = e.claude_session();
    let entry = into_needs_attention(&mut e, &fp);
    std::fs::remove_file(e.claude_file()).unwrap();
    std::fs::rename(e.root.join("parked"), e.claude_dir()).unwrap();
    let id = entry.file_name().unwrap().to_str().unwrap().to_string();
    retry(&mut e.ctx, &id).unwrap();
    assert_eq!(read_manifest(&entry).unwrap().state, State::Trashed);
    assert!(!e.claude_file().exists() && !e.claude_dir().exists());
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_TRASHED));
}

#[test]
fn codex_archive_unarchive_and_delete_calls() {
    let mut e = env();
    let fp = e.codex_session(false);
    let id = trash_session(&mut e.ctx, Agent::Codex, CODEX_ID, &fp).unwrap();
    assert_eq!(e.codex_archived(), Some(true));
    restore(&mut e.ctx, &id).unwrap();
    assert_eq!(e.codex_archived(), Some(false));
    let fp = {
        e.sync(Agent::Codex);
        e.fingerprint(Agent::Codex, CODEX_ID)
    };
    let id = trash_session(&mut e.ctx, Agent::Codex, CODEX_ID, &fp).unwrap();
    purge(&mut e.ctx, &id).unwrap();
    assert_eq!(e.codex_log(), "archive th1\nunarchive th1\narchive th1\ndelete --force th1\n");
    assert_eq!(e.codex_archived(), None);
    assert_eq!(e.status(Agent::Codex, CODEX_ID).as_deref(), Some(STATUS_MISSING));
}

#[test]
fn codex_empty_thread_skips_archive_and_deletes_on_purge() {
    let mut e = env();
    e.codex_session(false);
    // 创建后没有对话的空会话：状态库有记录，rollout 文件不存在，Codex 无法归档。
    std::fs::remove_file(e.root.join("codex/sessions/rollout-th1.jsonl")).unwrap();
    e.sync(Agent::Codex);
    let fp = e.fingerprint(Agent::Codex, CODEX_ID);
    let id = trash_session(&mut e.ctx, Agent::Codex, CODEX_ID, &fp).unwrap();
    assert_eq!(e.status(Agent::Codex, CODEX_ID).as_deref(), Some(STATUS_TRASHED));
    restore(&mut e.ctx, &id).unwrap();
    assert_eq!(e.codex_log(), "", "空会话移入与还原都不调用 Codex");
    e.sync(Agent::Codex);
    let fp = e.fingerprint(Agent::Codex, CODEX_ID);
    let id = trash_session(&mut e.ctx, Agent::Codex, CODEX_ID, &fp).unwrap();
    purge(&mut e.ctx, &id).unwrap();
    assert_eq!(e.codex_log(), "delete --force th1\n");
    assert_eq!(e.codex_archived(), None);
}

#[test]
fn codex_empty_thread_with_new_conversation_not_deleted() {
    let mut e = env();
    e.codex_session(false);
    let rollout = e.root.join("codex/sessions/rollout-th1.jsonl");
    std::fs::remove_file(&rollout).unwrap();
    e.sync(Agent::Codex);
    let fp = e.fingerprint(Agent::Codex, CODEX_ID);
    let id = trash_session(&mut e.ctx, Agent::Codex, CODEX_ID, &fp).unwrap();
    // 移入后在 Codex 中继续使用这个线程，产生了 rollout 文件。
    std::fs::write(&rollout, "").unwrap();
    let err = purge(&mut e.ctx, &id).unwrap_err().to_string();
    assert!(err.contains("新对话"), "{err}");
    assert_eq!(e.codex_log(), "", "不得调用 delete");
    assert_eq!(e.codex_archived(), Some(false));
    assert_eq!(e.status(Agent::Codex, CODEX_ID).as_deref(), Some(STATUS_TRASHED), "条目仍在回收区，可以还原");
    let entry = e.ctx.paths.trash_dir().join(&id);
    assert_eq!(read_manifest(&entry).unwrap().state, State::Trashed, "拦截发生在删除开始之前，清单不得进入删除中");
    restore(&mut e.ctx, &id).unwrap();
    assert_eq!(e.codex_log(), "", "还原也不调用 Codex");
}

#[test]
fn codex_empty_thread_retry_purge_checks_new_conversation() {
    let mut e = env();
    e.codex_session(false);
    let rollout = e.root.join("codex/sessions/rollout-th1.jsonl");
    std::fs::remove_file(&rollout).unwrap();
    e.sync(Agent::Codex);
    let fp = e.fingerprint(Agent::Codex, CODEX_ID);
    let id = trash_session(&mut e.ctx, Agent::Codex, CODEX_ID, &fp).unwrap();
    // 第一次彻底删除时 Codex 命令失败，条目变为需要处理。
    std::fs::write(e.root.join("fake-codex"), format!("#!/bin/sh\necho \"$@\" >> '{}'\nexit 1\n", e.root.join("codex.log").display())).unwrap();
    assert!(purge(&mut e.ctx, &id).is_err());
    let entry = e.ctx.paths.trash_dir().join(&id);
    assert_eq!(read_manifest(&entry).unwrap().state, State::NeedsAttention);
    // 之后在 Codex 中用这个线程开始了对话，再点重试。
    std::fs::write(&rollout, "").unwrap();
    let err = retry(&mut e.ctx, &id).unwrap_err().to_string();
    assert!(err.contains("新对话"), "{err}");
    assert_eq!(e.codex_log(), "delete --force th1\n", "重试不得再次调用 delete");
    assert_eq!(read_manifest(&entry).unwrap().state, State::Trashed, "线程仍在，条目退回在回收区");
    restore(&mut e.ctx, &id).unwrap();
}

#[test]
fn codex_running_thread_refused_before_any_change() {
    let mut e = env();
    let fp = e.codex_session(false);
    // Codex 中仍打开着的线程有写入锁文件，codex archive 会失败。
    std::fs::create_dir_all(e.root.join("codex/thread-writer-locks")).unwrap();
    std::fs::write(e.root.join("codex/thread-writer-locks/th1.lock"), "").unwrap();
    let err = trash_session(&mut e.ctx, Agent::Codex, CODEX_ID, &fp).unwrap_err().to_string();
    assert!(err.contains("正在运行"), "{err}");
    assert_eq!(e.codex_log(), "", "不调用 Codex");
    assert!(e.entries().is_empty(), "不写回收区清单");
    assert_eq!(e.status(Agent::Codex, CODEX_ID).as_deref(), Some(STATUS_ACTIVE));
}

#[test]
fn codex_trash_ignores_launch_command() {
    let mut e = env();
    // 网页可改的启动命令只用于终端启动，归档仍调用配置文件中的 bin(替身)。
    e.ctx.config.write().unwrap().agents.get_mut(&Agent::Codex).unwrap().launch = "/usr/bin/false --yolo".into();
    let fp = e.codex_session(false);
    trash_session(&mut e.ctx, Agent::Codex, CODEX_ID, &fp).unwrap();
    assert_eq!(e.codex_log(), "archive th1\n");
    assert_eq!(e.codex_archived(), Some(true));
}

#[test]
fn codex_pre_archived_left_untouched() {
    let mut e = env();
    let fp = e.codex_session(true);
    let id = trash_session(&mut e.ctx, Agent::Codex, CODEX_ID, &fp).unwrap();
    restore(&mut e.ctx, &id).unwrap();
    assert_eq!(e.codex_log(), "", "原本已归档的线程不调用 archive/unarchive");
    assert_eq!(e.codex_archived(), Some(true));
}

/// 对账两次，第二次不应再改变任何状态。
fn reconcile_twice(e: &mut Env) -> ReconcileReport {
    let first = reconcile(&mut e.ctx);
    let snapshot = (e.entries(), e.ctx.index.trash_entries().unwrap(), e.status(Agent::Claude, CLAUDE_ID));
    reconcile(&mut e.ctx);
    assert_eq!(snapshot, (e.entries(), e.ctx.index.trash_entries().unwrap(), e.status(Agent::Claude, CLAUDE_ID)));
    first
}

#[test]
fn crash_mid_trash_is_rolled_back() {
    let mut e = env();
    let fp = e.claude_session();
    assert!(trash_with(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp, &crash_at(Boundary::StepDone(0))).is_err());
    assert!(!e.claude_file().exists(), "模拟中断时第一步已生效");
    reconcile_twice(&mut e);
    assert!(e.claude_file().is_file() && e.claude_dir().is_dir());
    assert!(e.entries().is_empty());
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_ACTIVE));
}

#[test]
fn crash_after_applied_is_committed() {
    let mut e = env();
    let fp = e.claude_session();
    assert!(trash_with(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp, &crash_at(Boundary::Applied)).is_err());
    assert!(e.ctx.index.trash_entries().unwrap().is_empty());
    reconcile_twice(&mut e);
    assert_eq!(e.ctx.index.trash_entries().unwrap().len(), 1);
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_TRASHED));
    assert_eq!(read_manifest(&e.entries()[0]).unwrap().state, State::Trashed);
}

#[test]
fn crash_mid_restore_is_completed() {
    let mut e = env();
    let fp = e.claude_session();
    let id = trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp).unwrap();
    assert!(restore_with(&mut e.ctx, &id, &crash_at(Boundary::StepDone(0))).is_err());
    reconcile_twice(&mut e);
    assert!(e.claude_file().is_file() && e.claude_dir().is_dir());
    assert!(e.entries().is_empty());
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_ACTIVE));
}

#[test]
fn crash_after_restored_is_committed() {
    let mut e = env();
    let fp = e.claude_session();
    let id = trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp).unwrap();
    assert!(restore_with(&mut e.ctx, &id, &crash_at(Boundary::Restored)).is_err());
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_TRASHED));
    reconcile_twice(&mut e);
    assert!(e.entries().is_empty());
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_ACTIVE));
}

#[test]
fn crash_after_purged_is_committed() {
    let mut e = env();
    let fp = e.claude_session();
    let id = trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp).unwrap();
    assert!(purge_with(&mut e.ctx, &id, &crash_at(Boundary::Purged)).is_err());
    assert!(e.status(Agent::Claude, CLAUDE_ID).is_some());
    reconcile_twice(&mut e);
    assert!(e.entries().is_empty());
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_MISSING));
    assert_eq!(e.ctx.index.indexed_messages(Agent::Claude, CLAUDE_ID).unwrap()[0].text(), "你好");
    assert!(e.ctx.index.trash_entries().unwrap().is_empty());
}

#[test]
fn both_paths_exist_needs_attention_keeps_both() {
    let mut e = env();
    let fp = e.claude_session();
    assert!(trash_with(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp, &crash_at(Boundary::StepDone(0))).is_err());
    std::fs::write(e.claude_file(), "同名新文件").unwrap();
    let report = reconcile_twice(&mut e);
    assert_eq!(report.needs_attention, 1);
    let entry = e.entries().pop().unwrap();
    assert_eq!(read_manifest(&entry).unwrap().state, State::NeedsAttention);
    assert!(entry.join("payload").join(format!("{CLAUDE_ID}.jsonl")).is_file());
    assert_eq!(std::fs::read_to_string(e.claude_file()).unwrap(), "同名新文件");
}

#[test]
fn opencode_trash_rejected_without_writes() {
    let mut e = env();
    let home = e.root.join("opencode");
    std::fs::create_dir_all(&home).unwrap();
    let db = Connection::open(home.join("opencode.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, parent_id TEXT, directory TEXT NOT NULL,
           title TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, time_archived INTEGER, model TEXT);
         INSERT INTO session_v2 VALUES ('oc1', 'p', NULL, '/work', 't', 1, 2, NULL, NULL);",
    )
    .unwrap();
    e.sync(Agent::OpenCode);
    let fp = e.fingerprint(Agent::OpenCode, "oc1");
    let err = trash_session(&mut e.ctx, Agent::OpenCode, "oc1", &fp).unwrap_err().to_string();
    assert!(err.contains("OpenCode 会话请在 OpenCode 中删除"), "{err}");
    assert!(e.entries().is_empty());
    assert_eq!(e.status(Agent::OpenCode, "oc1").as_deref(), Some(STATUS_ACTIVE));
}

#[test]
fn missing_entry_dir_cleans_index_row() {
    let mut e = env();
    let fp = e.claude_session();
    let id = trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp).unwrap();
    std::fs::remove_dir_all(e.ctx.paths.trash_dir().join(&id)).unwrap();
    reconcile(&mut e.ctx);
    assert!(e.ctx.index.trash_entries().unwrap().is_empty());
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_MISSING));
}

#[test]
fn rollback_never_deletes_unaccounted_payload() {
    let mut e = env();
    let fp = e.claude_session();
    let dir = e.claude_dir();
    let trash_dir = e.ctx.paths.trash_dir();
    let hook = move |b: Boundary| {
        match b {
            Boundary::StepDone(0) => std::fs::remove_dir_all(&dir).unwrap(),
            // 模拟“已移入回收区但未记入清单”的文件(例如改名成功后目录落盘失败)。
            Boundary::BeforeRollback => {
                let entry = std::fs::read_dir(&trash_dir).unwrap().next().unwrap().unwrap().path();
                std::fs::write(entry.join("payload/unrecorded.jsonl"), "唯一副本").unwrap();
            }
            _ => {}
        }
        Flow::Continue
    };
    assert!(trash_with(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp, &hook).is_err());
    assert!(e.claude_file().is_file(), "已记录的步骤应已撤销");
    let entry = e.entries().pop().expect("回收区中仍有未记录的文件时不得删除条目目录");
    assert_eq!(read_manifest(&entry).unwrap().state, State::NeedsAttention);
    assert_eq!(std::fs::read_to_string(entry.join("payload/unrecorded.jsonl")).unwrap(), "唯一副本");
}

#[test]
fn unsafe_plan_paths_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let home_buf = dir.path().canonicalize().unwrap().join(".gemini");
    std::fs::create_dir_all(home_buf.join("tmp/p/chats")).unwrap();
    let home = home_buf.as_path();
    let ok = TrashPlan { steps: vec![StepKind::MovePath { from: home.join("tmp/p/chats/s.json"), to_rel: "chats/s.json".into() }] };
    assert!(validate_plan(&ok, home).is_ok());
    for (from, to_rel) in [
        (PathBuf::from("/etc/passwd"), PathBuf::from("passwd")),
        (home.join("tmp/../../../etc/passwd"), PathBuf::from("passwd")),
        (home.join("tmp/p/x"), PathBuf::from("../escape")),
        (home.join("tmp/p/x"), PathBuf::from("/abs")),
        (PathBuf::from("relative/x"), PathBuf::from("x")),
    ] {
        let plan = TrashPlan { steps: vec![StepKind::MovePath { from: from.clone(), to_rel: to_rel.clone() }] };
        assert!(validate_plan(&plan, home).is_err(), "应拒绝 {} -> {}", from.display(), to_rel.display());
    }
}

/// 把 Codex 替身改成“返回成功但不改任何状态”，并记录收到的 CODEX_HOME。
fn codex_noop_stub(e: &Env) {
    let stub = e.root.join("fake-codex");
    std::fs::write(&stub, format!("#!/bin/sh\necho \"$CODEX_HOME|$CODEX_SQLITE_HOME $@\" >> '{}'\nexit 0\n", e.root.join("codex.log").display())).unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn codex_unverified_success_keeps_manifest() {
    let mut e = env();
    let fp = e.codex_session(false);
    codex_noop_stub(&e);
    let err = trash_session(&mut e.ctx, Agent::Codex, CODEX_ID, &fp).unwrap_err().to_string();
    assert!(err.contains("状态库"), "{err}");
    let entry = e.entries().pop().expect("命令可能已作用于其他数据时必须保留清单");
    assert_eq!(read_manifest(&entry).unwrap().state, State::NeedsAttention);
    assert_eq!(e.codex_log().lines().count(), 1, "不得再调用 unarchive 回滚");
}

#[test]
fn codex_runs_with_configured_home() {
    let mut e = env();
    let fp = e.codex_session(false);
    codex_noop_stub(&e);
    let _ = trash_session(&mut e.ctx, Agent::Codex, CODEX_ID, &fp);
    let home = e.root.join("codex");
    assert_eq!(e.codex_log(), format!("{}|{} archive th1\n", home.display(), home.display()));
}

#[test]
fn unreadable_manifest_keeps_index_row() {
    let mut e = env();
    let fp = e.claude_session();
    let id = trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp).unwrap();
    std::fs::write(e.ctx.paths.trash_dir().join(&id).join("manifest.json"), "{损坏").unwrap();
    let report = reconcile(&mut e.ctx);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(e.ctx.index.trash_entries().unwrap().len(), 1, "清单读取失败时不得删除索引中的回收条目");
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_TRASHED));
}

#[test]
fn unreadable_trash_dir_keeps_index_rows() {
    let mut e = env();
    let fp = e.claude_session();
    trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp).unwrap();
    let trash_dir = e.ctx.paths.trash_dir();
    std::fs::set_permissions(&trash_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let report = reconcile(&mut e.ctx);
    std::fs::set_permissions(&trash_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!report.errors.is_empty());
    assert_eq!(e.ctx.index.trash_entries().unwrap().len(), 1, "回收区目录无法枚举时不做孤立条目清理");
}

#[test]
fn symlinked_source_outside_home_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(home.join("tmp")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("f.json"), "x").unwrap();
    std::os::unix::fs::symlink(&outside, home.join("tmp/link")).unwrap();
    let plan = TrashPlan { steps: vec![StepKind::MovePath { from: home.join("tmp/link/f.json"), to_rel: "f.json".into() }] };
    assert!(validate_plan(&plan, &home).is_err(), "经符号链接指向数据目录之外的路径必须拒绝");
}

#[test]
fn replayed_manifest_outside_home_refused() {
    let mut e = env();
    let fp = e.claude_session();
    let id = trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp).unwrap();
    let entry = e.ctx.paths.trash_dir().join(&id);
    let mut m = read_manifest(&entry).unwrap();
    let outside = e.root.join("outside/evil.jsonl");
    if let StepKind::MovePath { from, .. } = &mut m.steps[0].kind {
        *from = outside.clone();
    }
    std::fs::write(entry.join("manifest.json"), serde_json::to_vec(&m).unwrap()).unwrap();
    let err = restore(&mut e.ctx, &id).unwrap_err().to_string();
    assert!(err.contains("不安全的路径"), "{err}");
    assert!(!outside.exists());
    assert!(entry.join("payload").join(format!("{CLAUDE_ID}.jsonl")).exists());
}

#[test]
fn codex_sqlite_home_override_refused_without_calling_cli() {
    let mut e = env();
    let fp = e.codex_session(false);
    std::fs::write(e.root.join("codex/config.toml"), "sqlite_home = \"/somewhere/else\"\n").unwrap();
    let err = trash_session(&mut e.ctx, Agent::Codex, CODEX_ID, &fp).unwrap_err().to_string();
    assert!(err.contains("sqlite_home"), "{err}");
    assert_eq!(e.codex_log(), "", "无法确认状态库一致时不得调用 Codex");
    assert!(e.entries().is_empty());
}

#[test]
fn codex_data_root_change_refuses_restore() {
    let mut e = env();
    let fp = e.codex_session(false);
    let id = trash_session(&mut e.ctx, Agent::Codex, CODEX_ID, &fp).unwrap();
    std::fs::copy(e.root.join("codex/state_5.sqlite"), e.root.join("codex/state_6.sqlite")).unwrap();
    let err = restore(&mut e.ctx, &id).unwrap_err().to_string();
    assert!(err.contains("状态库"), "{err}");
    assert_eq!(e.codex_log(), "archive th1\n", "数据目录变化后不得调用 unarchive");
}

#[test]
fn enumerated_entry_of_unexpected_type_keeps_index_row() {
    let mut e = env();
    let fp = e.claude_session();
    let id = trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp).unwrap();
    let entry = e.ctx.paths.trash_dir().join(&id);
    let parked = e.root.join("parked-entry");
    std::fs::rename(&entry, &parked).unwrap();
    std::os::unix::fs::symlink(e.root.join("nowhere"), &entry).unwrap();
    let report = reconcile(&mut e.ctx);
    assert!(!report.errors.is_empty());
    assert_eq!(e.ctx.index.trash_entries().unwrap().len(), 1, "已枚举到但类型异常的条目不得被当作不存在");
}

#[test]
fn index_only_entry_restores_when_data_root_gone() {
    let mut e = env();
    e.claude_session();
    let home = e.root.join("claude");
    std::fs::remove_dir_all(&home).unwrap();
    e.sync(Agent::Claude);
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_MISSING));
    let fp = e.fingerprint(Agent::Claude, CLAUDE_ID);
    let id = trash_session(&mut e.ctx, Agent::Claude, CLAUDE_ID, &fp).unwrap();
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_TRASHED));
    restore(&mut e.ctx, &id).unwrap();
    assert_eq!(e.status(Agent::Claude, CLAUDE_ID).as_deref(), Some(STATUS_MISSING), "只含索引的条目还原后仍是 missing");
    assert_eq!(e.ctx.index.indexed_messages(Agent::Claude, CLAUDE_ID).unwrap()[0].text(), "你好");
    assert!(!home.exists(), "还原不得创建源目录");
    assert!(e.entries().is_empty());
}
