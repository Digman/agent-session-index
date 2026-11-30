//! 后台串行队列：同步与回收区操作在同一个线程中依次执行，
//! 保证同一时刻只有一个任务改动索引与原始数据(方案第 8、12.2 节)。

use std::collections::{BTreeMap, HashSet};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde::Serialize;

use crate::config::{Config, Paths};
use crate::index::Index;
use crate::model::Agent;
use crate::sources::{Source, source_for};
use crate::sync::{SyncReport, sync_agent};

/// 后台线程独占的上下文。
pub struct WorkerCtx {
    pub index: Index,
    pub sources: Vec<Box<dyn Source>>,
    pub paths: Paths,
    pub config: Arc<RwLock<Config>>,
}

/// 同步进度，供 `GET /api/sync/status` 返回。
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SyncStatus {
    pub running: bool,
    pub current: Option<Agent>,
    pub done: usize,
    pub total: usize,
    pub last: BTreeMap<Agent, SyncReport>,
}

type Task = Box<dyn FnOnce(&mut WorkerCtx) + Send>;

/// 定时同步线程检查间隔；改小同步间隔后最迟这么久生效。
const SCHEDULE_TICK: Duration = Duration::from_secs(30);

/// 距上次定时同步 `elapsed` 后是否该再同步；`minutes` 为 0 表示关闭定时同步。
fn sync_due(elapsed: Duration, minutes: u32) -> bool {
    minutes > 0 && elapsed >= Duration::from_secs(u64::from(minutes) * 60)
}

enum Job {
    /// 同步指定 agent；None 表示全部已导入的 agent。
    Sync(Option<Agent>),
    /// 在后台线程中执行任意操作(回收区、导入标记等)。
    Run(Task),
}

/// 向后台线程提交任务的句柄，可在多个线程间克隆共享。
#[derive(Clone)]
pub struct WorkerHandle {
    tx: mpsc::Sender<Job>,
    status: Arc<Mutex<SyncStatus>>,
    pending: Arc<Mutex<HashSet<Option<Agent>>>>,
}

impl WorkerHandle {
    /// 启动后台线程：先执行 `startup`(例如回收区对账)，再按顺序处理队列。
    pub fn start(mut ctx: WorkerCtx, startup: impl FnOnce(&mut WorkerCtx) + Send + 'static) -> WorkerHandle {
        let (tx, rx) = mpsc::channel::<Job>();
        let handle = WorkerHandle {
            tx,
            status: Arc::new(Mutex::new(SyncStatus::default())),
            pending: Arc::new(Mutex::new(HashSet::new())),
        };
        let worker = handle.clone();
        std::thread::Builder::new()
            .name("agent-session-index-worker".into())
            .spawn(move || {
                startup(&mut ctx);
                for job in rx {
                    match job {
                        Job::Sync(target) => worker.run_sync(&mut ctx, target),
                        Job::Run(task) => task(&mut ctx),
                    }
                }
            })
            .expect("启动后台线程失败");
        handle
    }

    /// 启动定时同步线程：每 `SCHEDULE_TICK` 检查一次，距上次定时同步满 `interval_minutes()` 分钟就提交全部已导入
    /// agent 的同步。每次都重新读取间隔，设置页改动不必重启即可生效；第一次定时同步在启动后满一个间隔时发生。
    pub fn spawn_scheduler(&self, interval_minutes: impl Fn() -> u32 + Send + 'static) {
        let ticker = self.clone();
        std::thread::Builder::new()
            .name("agent-session-index-scheduler".into())
            .spawn(move || {
                let mut last = Instant::now();
                loop {
                    std::thread::sleep(SCHEDULE_TICK);
                    if sync_due(last.elapsed(), interval_minutes()) {
                        ticker.enqueue_sync(None);
                        last = Instant::now();
                    }
                }
            })
            .expect("启动定时同步线程失败");
    }

    /// 提交同步；同一目标已在队列中等待时合并，不重复提交。
    pub fn enqueue_sync(&self, agent: Option<Agent>) {
        let mut pending = self.pending.lock().expect("同步队列锁中毒");
        if pending.insert(agent) && self.tx.send(Job::Sync(agent)).is_err() {
            pending.remove(&agent);
        }
    }

    /// 在后台队列中立即同步一次并等它完成，返回完成后的进度；与其他同步、回收区操作一样串行执行。
    pub fn sync_and_wait(&self, agent: Option<Agent>) -> Result<SyncStatus> {
        let me = self.clone();
        self.run(move |ctx| me.run_sync(ctx, agent))?;
        Ok(self.status())
    }

    /// 提交任务但不等待结果。
    pub fn spawn(&self, f: impl FnOnce(&mut WorkerCtx) + Send + 'static) {
        let _ = self.tx.send(Job::Run(Box::new(f)));
    }

    /// 提交任务并阻塞等待其返回值；后台线程已退出时返回错误。
    pub fn run<T: Send + 'static>(&self, f: impl FnOnce(&mut WorkerCtx) -> T + Send + 'static) -> Result<T> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Job::Run(Box::new(move |ctx| {
                let _ = tx.send(f(ctx));
            })))
            .map_err(|_| anyhow!(crate::i18n::tr("后台任务已停止", "The background worker has stopped")))?;
        rx.recv().map_err(|_| anyhow!(crate::i18n::tr("后台任务已停止", "The background worker has stopped")))
    }

    /// 执行一次同步并更新进度；开始执行时从等待集合中移除，之后的新请求会重新排队。
    fn run_sync(&self, ctx: &mut WorkerCtx, target: Option<Agent>) {
        self.pending.lock().expect("同步队列锁中毒").remove(&target);
        let agents = match target {
            Some(a) => vec![a],
            None => ctx.index.imported_agents().unwrap_or_default(),
        };
        let WorkerCtx { index, sources, .. } = ctx;
        for agent in agents {
            let Some(source) = source_for(sources, agent) else { continue };
            self.update_status(|s| {
                s.running = true;
                s.current = Some(agent);
                s.done = 0;
                s.total = 0;
            });
            let report = sync_agent(index, source, &|done, total| {
                self.update_status(|s| {
                    s.done = done;
                    s.total = total;
                })
            });
            self.update_status(|s| {
                s.last.insert(agent, report);
            });
        }
        self.update_status(|s| {
            s.running = false;
            s.current = None;
        });
    }

    fn update_status(&self, f: impl FnOnce(&mut SyncStatus)) {
        f(&mut self.status.lock().expect("同步状态锁中毒"));
    }

    /// 当前同步进度的快照。
    pub fn status(&self) -> SyncStatus {
        self.status.lock().expect("同步状态锁中毒").clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Detection, ParsedSession, SessionMeta, SessionStub};
    use crate::sync::tests::FakeSource;
    use std::path::Path;
    use std::sync::atomic::Ordering;

    struct Shared(Arc<FakeSource>);

    impl Source for Shared {
        fn agent(&self) -> Agent {
            self.0.agent()
        }
        fn detect(&self) -> Detection {
            self.0.detect()
        }
        fn scan(&self) -> Result<Vec<SessionStub>> {
            self.0.scan()
        }
        fn load(&self, stub: &SessionStub) -> Result<ParsedSession> {
            self.0.load(stub)
        }
        fn resume_args(&self, meta: &SessionMeta) -> Vec<String> {
            self.0.resume_args(meta)
        }
        fn fork_args(&self, meta: &SessionMeta) -> Result<Vec<String>> {
            self.0.fork_args(meta)
        }
        fn new_session_args(&self, prompt: &str, dir: &Path) -> Vec<String> {
            self.0.new_session_args(prompt, dir)
        }
    }

    fn start(fake: Arc<FakeSource>) -> (tempfile::TempDir, WorkerHandle) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { config_file: dir.path().join("config.toml"), data_dir: dir.path().join("data") };
        let mut index = Index::open(&paths.index_db()).unwrap();
        index.set_imported(Agent::Claude, true).unwrap();
        let ctx = WorkerCtx {
            index,
            sources: vec![Box::new(Shared(fake))],
            paths,
            config: Arc::new(RwLock::new(Config::default())),
        };
        (dir, WorkerHandle::start(ctx, |_| {}))
    }

    #[test]
    fn startup_runs_before_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { config_file: dir.path().join("c.toml"), data_dir: dir.path().join("d") };
        let ctx = WorkerCtx {
            index: Index::open(&paths.index_db()).unwrap(),
            sources: Vec::new(),
            paths,
            config: Arc::new(RwLock::new(Config::default())),
        };
        let handle = WorkerHandle::start(ctx, |ctx| ctx.index.set_imported(Agent::Grok, true).unwrap());
        assert_eq!(handle.run(|ctx| ctx.index.imported_agents().unwrap()).unwrap(), vec![Agent::Grok]);
    }

    #[test]
    fn sync_updates_status_and_index() {
        let fake = Arc::new(FakeSource::default());
        fake.set(&[("a", "1", "正文")]);
        let (_d, handle) = start(fake);
        handle.enqueue_sync(None);
        let found = handle.run(|ctx| ctx.index.get_session(Agent::Claude, "a").unwrap().is_some()).unwrap();
        assert!(found);
        let st = handle.status();
        assert!(!st.running);
        assert_eq!(st.last[&Agent::Claude].updated, 1);
    }

    #[test]
    fn sync_due_after_full_interval_and_never_when_off() {
        let min = Duration::from_secs(60);
        assert!(!sync_due(min * 9, 10));
        assert!(sync_due(min * 10, 10));
        assert!(sync_due(min * 25, 10));
        assert!(!sync_due(min * 1000, 0), "间隔为 0 表示关闭定时同步");
        assert!(sync_due(min, 1));
    }

    #[test]
    fn duplicate_sync_jobs_coalesced() {
        let fake = Arc::new(FakeSource::default());
        let (_d, handle) = start(fake.clone());
        let (release, wait) = mpsc::channel::<()>();
        handle.spawn(move |_| wait.recv().unwrap());
        for _ in 0..3 {
            handle.enqueue_sync(Some(Agent::Claude));
        }
        release.send(()).unwrap();
        handle.run(|_| ()).unwrap();
        assert_eq!(fake.scans.load(Ordering::SeqCst), 1);
    }
}
