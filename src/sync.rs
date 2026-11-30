//! 单个 agent 的增量同步(方案第 8 节)。

use std::collections::HashSet;

use serde::Serialize;

use crate::index::{Index, PARSE_VERSION, STATUS_MISSING, SessionRecord};
use crate::model::Agent;
use crate::sources::Source;

/// 每批写入的会话数，一批一个事务。
pub const BATCH_SIZE: usize = 200;
/// 报告中保留的错误条数上限。
const MAX_ERRORS: usize = 20;

/// 一次同步的结果。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SyncReport {
    pub agent: Agent,
    pub scanned: usize,
    pub updated: usize,
    pub missing: usize,
    pub errors: Vec<String>,
}

/// 同步一个 agent：扫描 → 比对指纹 → 重新解析变化的会话 → 标记消失的会话。
/// 扫描失败时只记录错误，不做 missing 判定；单个会话解析失败计入错误但不中断。
/// `progress(已处理, 总数)` 在每个需要解析的会话之后调用。
pub fn sync_agent(index: &mut Index, source: &dyn Source, progress: &dyn Fn(usize, usize)) -> SyncReport {
    let agent = source.agent();
    let mut report = SyncReport { agent, scanned: 0, updated: 0, missing: 0, errors: Vec::new() };
    let push_error = |report: &mut SyncReport, e: String| {
        if report.errors.len() < MAX_ERRORS {
            report.errors.push(e);
        }
    };

    let stubs = match source.scan() {
        Ok(stubs) => stubs,
        Err(e) => {
            push_error(&mut report, crate::t!("扫描失败：{:#}", "Scan failed: {:#}", e));
            let _ = index.record_sync(agent, report.errors.first().map(String::as_str));
            return report;
        }
    };
    report.scanned = stubs.len();
    let known = match index.fingerprints(agent) {
        Ok(k) => k,
        Err(e) => {
            push_error(&mut report, crate::t!("读取索引失败：{:#}", "Failed to read the index: {:#}", e));
            return report;
        }
    };
    // 指纹变化、新出现、此前被标记为 missing 后重新出现，或按旧版解析规则写入的会话需要重新解析。
    let changed: Vec<_> = stubs
        .iter()
        .filter(|s| {
            known.get(&s.native_id).is_none_or(|(fp, status, version)| {
                *fp != s.fingerprint || status == STATUS_MISSING || *version < PARSE_VERSION
            })
        })
        .collect();
    let total = changed.len();
    let mut batch = Vec::with_capacity(BATCH_SIZE);
    for (i, stub) in changed.into_iter().enumerate() {
        match source.load(stub) {
            Ok(parsed) => batch.push(SessionRecord {
                meta: parsed.meta,
                fingerprint: stub.fingerprint.clone(),
                location: stub.location.clone(),
                messages: parsed.messages,
            }),
            Err(e) => push_error(&mut report, crate::t!("{}：{:#}", "{}: {:#}", stub.native_id, e)),
        }
        if batch.len() >= BATCH_SIZE {
            report.updated += flush(index, &mut batch, &mut report.errors);
        }
        progress(i + 1, total);
    }
    report.updated += flush(index, &mut batch, &mut report.errors);

    let keep: HashSet<String> = stubs.into_iter().map(|s| s.native_id).collect();
    match index.mark_missing(agent, &keep) {
        Ok(n) => report.missing = n,
        Err(e) => push_error(&mut report, crate::t!("标记缺失会话失败：{:#}", "Failed to mark missing sessions: {:#}", e)),
    }
    let _ = index.record_sync(agent, report.errors.first().map(String::as_str));
    report
}

/// 写入一批会话并清空批次，返回成功写入的数量；写入失败时记录错误。
fn flush(index: &mut Index, batch: &mut Vec<SessionRecord>, errors: &mut Vec<String>) -> usize {
    if batch.is_empty() {
        return 0;
    }
    let n = batch.len();
    let result = index.upsert_sessions(batch);
    batch.clear();
    match result {
        Ok(()) => n,
        Err(e) => {
            if errors.len() < MAX_ERRORS {
                errors.push(crate::t!("写入索引失败：{:#}", "Failed to write the index: {:#}", e));
            }
            0
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::index::tests::temp_index;
    use crate::index::{STATUS_ACTIVE, STATUS_TRASHED};
    use crate::model::{Block, Detection, Message, ParsedSession, Role, SessionMeta, SessionStub};
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 内存中的替身数据源：`sessions` 为 (ID, 指纹, 正文)；`fail_scan`、`fail_load` 模拟读取失败。
    #[derive(Default)]
    pub struct FakeSource {
        pub sessions: Mutex<Vec<(String, String, String)>>,
        pub fail_scan: Mutex<bool>,
        pub fail_load: Mutex<HashSet<String>>,
        pub scans: AtomicUsize,
    }

    impl FakeSource {
        pub fn set(&self, items: &[(&str, &str, &str)]) {
            *self.sessions.lock().unwrap() =
                items.iter().map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string())).collect();
        }
    }

    impl Source for FakeSource {
        fn agent(&self) -> Agent {
            Agent::Claude
        }
        fn detect(&self) -> Detection {
            Detection { home: "/fake".into(), exists: true }
        }
        fn scan(&self) -> anyhow::Result<Vec<SessionStub>> {
            self.scans.fetch_add(1, Ordering::SeqCst);
            if *self.fail_scan.lock().unwrap() {
                anyhow::bail!("数据库繁忙");
            }
            Ok(self
                .sessions
                .lock()
                .unwrap()
                .iter()
                .map(|(id, fp, _)| SessionStub { native_id: id.clone(), fingerprint: fp.clone(), location: "/fake".into() })
                .collect())
        }
        fn load(&self, stub: &SessionStub) -> anyhow::Result<ParsedSession> {
            if self.fail_load.lock().unwrap().contains(&stub.native_id) {
                anyhow::bail!("解析失败");
            }
            let text = self.sessions.lock().unwrap().iter().find(|s| s.0 == stub.native_id).unwrap().2.clone();
            let mut meta = SessionMeta::new(Agent::Claude, stub.native_id.clone());
            meta.title = text.clone();
            meta.first_prompt = text.clone();
            Ok(ParsedSession { meta, messages: vec![Message { role: Role::User, ts: None, blocks: vec![Block::Text { text }] }] })
        }
        fn resume_args(&self, _meta: &SessionMeta) -> Vec<String> {
            Vec::new()
        }
        fn fork_args(&self, _meta: &SessionMeta) -> anyhow::Result<Vec<String>> {
            Ok(Vec::new())
        }
        fn new_session_args(&self, _prompt: &str, _dir: &Path) -> Vec<String> {
            Vec::new()
        }
    }

    fn status(index: &Index, id: &str) -> String {
        index.get_session(Agent::Claude, id).unwrap().unwrap().status
    }

    #[test]
    fn new_session_indexed() {
        let (_d, mut index) = temp_index();
        let src = FakeSource::default();
        src.set(&[("a", "1", "第一条"), ("b", "1", "第二条")]);
        let r = sync_agent(&mut index, &src, &|_, _| {});
        assert_eq!((r.scanned, r.updated, r.missing), (2, 2, 0));
        assert!(r.errors.is_empty());
        assert_eq!(index.get_session(Agent::Claude, "a").unwrap().unwrap().meta.title, "第一条");
    }

    #[test]
    fn changed_fingerprint_reloaded_and_unchanged_skipped() {
        let (_d, mut index) = temp_index();
        let src = FakeSource::default();
        src.set(&[("a", "1", "旧"), ("b", "1", "不变")]);
        sync_agent(&mut index, &src, &|_, _| {});
        src.set(&[("a", "2", "新"), ("b", "1", "不变")]);
        let r = sync_agent(&mut index, &src, &|_, _| {});
        assert_eq!(r.updated, 1);
        assert_eq!(index.get_session(Agent::Claude, "a").unwrap().unwrap().meta.title, "新");
    }

    #[test]
    fn stale_parse_version_reloaded_once() {
        let (_d, mut index) = temp_index();
        let src = FakeSource::default();
        src.set(&[("a", "1", "旧规则解析")]);
        sync_agent(&mut index, &src, &|_, _| {});
        // 解析规则升级前写入的会话：指纹不变，但解析版本落后。
        index.conn().execute("UPDATE sessions SET parse_version = 0", []).unwrap();
        src.set(&[("a", "1", "新规则解析")]);
        assert_eq!(sync_agent(&mut index, &src, &|_, _| {}).updated, 1);
        assert_eq!(index.get_session(Agent::Claude, "a").unwrap().unwrap().meta.title, "新规则解析");
        assert_eq!(sync_agent(&mut index, &src, &|_, _| {}).updated, 0);
    }

    #[test]
    fn vanished_marked_missing_and_reappears_active() {
        let (_d, mut index) = temp_index();
        let src = FakeSource::default();
        src.set(&[("a", "1", "x"), ("b", "1", "y")]);
        sync_agent(&mut index, &src, &|_, _| {});
        src.set(&[("a", "1", "x")]);
        assert_eq!(sync_agent(&mut index, &src, &|_, _| {}).missing, 1);
        assert_eq!(status(&index, "b"), STATUS_MISSING);
        src.set(&[("a", "1", "x"), ("b", "1", "y")]);
        sync_agent(&mut index, &src, &|_, _| {});
        assert_eq!(status(&index, "b"), STATUS_ACTIVE);
    }

    #[test]
    fn scan_error_does_not_mark_missing() {
        let (_d, mut index) = temp_index();
        let src = FakeSource::default();
        src.set(&[("a", "1", "x")]);
        sync_agent(&mut index, &src, &|_, _| {});
        *src.fail_scan.lock().unwrap() = true;
        let r = sync_agent(&mut index, &src, &|_, _| {});
        assert_eq!(r.missing, 0);
        assert_eq!(r.errors.len(), 1);
        assert_eq!(status(&index, "a"), STATUS_ACTIVE);
        let st = index.agent_states().unwrap().into_iter().find(|s| s.agent == Agent::Claude).unwrap();
        assert!(st.last_error.unwrap().contains("数据库繁忙"));
    }

    #[test]
    fn trashed_not_marked_missing() {
        let (_d, mut index) = temp_index();
        let src = FakeSource::default();
        src.set(&[("a", "1", "x")]);
        sync_agent(&mut index, &src, &|_, _| {});
        index.set_status(Agent::Claude, "a", STATUS_TRASHED).unwrap();
        src.set(&[]);
        sync_agent(&mut index, &src, &|_, _| {});
        assert_eq!(status(&index, "a"), STATUS_TRASHED);
    }

    #[test]
    fn load_error_counted_not_fatal() {
        let (_d, mut index) = temp_index();
        let src = FakeSource::default();
        src.set(&[("a", "1", "x"), ("bad", "1", "y")]);
        src.fail_load.lock().unwrap().insert("bad".into());
        let r = sync_agent(&mut index, &src, &|_, _| {});
        assert_eq!(r.updated, 1);
        assert_eq!(r.errors.len(), 1);
        assert!(index.get_session(Agent::Claude, "a").unwrap().is_some());
        assert!(index.get_session(Agent::Claude, "bad").unwrap().is_none());
    }

    #[test]
    fn progress_reports_total() {
        let (_d, mut index) = temp_index();
        let src = FakeSource::default();
        src.set(&[("a", "1", "x"), ("b", "1", "y"), ("c", "1", "z")]);
        let seen = Mutex::new(Vec::new());
        sync_agent(&mut index, &src, &|d, t| seen.lock().unwrap().push((d, t)));
        assert_eq!(*seen.lock().unwrap(), vec![(1, 3), (2, 3), (3, 3)]);
    }
}
