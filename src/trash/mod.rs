//! 回收区(方案第 12 节)：先写清单再改动原始数据，失败回滚，启动时按清单对账。
//!
//! 条目目录 `trash/<条目ID>/` 内含 `manifest.json`(权威状态)与 `payload/`(移入的文件)。
//! 所有操作都在后台串行线程中执行，与同步不会并发。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use rusqlite::OptionalExtension;

use crate::error::conflict;
use crate::i18n::tr;
use crate::index::{STATUS_ACTIVE, STATUS_MISSING, STATUS_TRASHED, TrashEntryRow, now_ms};
use crate::t;
use crate::launch::resolve_bin;
use crate::model::Agent;
use crate::sources::codex::open_ro;
use crate::sources::source_for;
use crate::sync::sync_agent;
use crate::worker::WorkerCtx;

/// 回收区计划中的一个步骤。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StepKind {
    /// 把原始路径同卷移动到条目目录的 `payload/<to_rel>`。
    MovePath { from: PathBuf, to_rel: PathBuf },
    /// 调用 `codex archive` 归档线程；`state_db` 用于只读核对归档状态。
    CodexArchive { thread_id: String, state_db: PathBuf },
}

/// 移入回收区需要执行的全部步骤。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrashPlan {
    pub steps: Vec<StepKind>,
}

/// 清单记录的操作类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Trash,
    Restore,
    Purge,
}

/// 清单状态(方案 12.2 状态机)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Pending,
    Applied,
    Trashed,
    Restoring,
    Restored,
    Purging,
    Purged,
    NeedsAttention,
}

impl State {
    /// 写入 `trash_entries.state` 的标识。
    pub fn as_str(self) -> &'static str {
        match self {
            State::Pending => "pending",
            State::Applied => "applied",
            State::Trashed => "trashed",
            State::Restoring => "restoring",
            State::Restored => "restored",
            State::Purging => "purging",
            State::Purged => "purged",
            State::NeedsAttention => "needs_attention",
        }
    }
}

/// 清单中的一个步骤及其当前状态。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepRecord {
    pub kind: StepKind,
    /// MovePath：文件当前位于 `payload/`；CodexArchive：线程当前处于本次操作造成的归档状态。
    pub applied: bool,
    /// 仅 CodexArchive：操作前是否已归档。原本已归档时本步骤不做任何事，还原时也不取消归档。
    pub pre_archived: Option<bool>,
    /// 仅 CodexArchive：线程没有 rollout 文件(创建后没有对话的空会话)。Codex 无法归档这类线程，
    /// 移入与还原时都不调用 Codex；彻底删除时仍用 `codex delete --force` 删除。
    #[serde(default)]
    pub no_rollout: bool,
}

/// 被移入回收区的会话。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestSession {
    pub agent: Agent,
    pub native_id: String,
    pub title: String,
    pub cwd: Option<String>,
    pub fingerprint: String,
}

/// `manifest.json` 的内容。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub op: Op,
    pub state: State,
    pub session: ManifestSession,
    pub steps: Vec<StepRecord>,
    pub trashed_at: i64,
    pub error: Option<String>,
}

/// 启动对账的结果。
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ReconcileReport {
    pub checked: usize,
    pub repaired: usize,
    pub needs_attention: usize,
    pub errors: Vec<String>,
}

/// 测试用的中断点：在这些位置可以模拟进程退出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Boundary {
    /// 第 N 个步骤完成并写入清单之后(移入或还原)。
    StepDone(usize),
    /// 移入的全部步骤完成、清单置为 applied 之后，索引提交之前。
    Applied,
    /// 开始回滚之前。
    BeforeRollback,
    /// 还原完成、清单置为 restored 之后，索引提交之前。
    Restored,
    /// 彻底删除完成、清单置为 purged 之后，索引提交之前。
    Purged,
}

/// 中断点处的处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flow {
    Continue,
    /// 只在测试中构造，用于模拟进程在该位置退出。
    #[cfg_attr(not(test), expect(dead_code, reason = "只在中断测试中构造"))]
    Crash,
}

type Hook<'a> = &'a dyn Fn(Boundary) -> Flow;

fn no_hook(_: Boundary) -> Flow {
    Flow::Continue
}

/// 把会话移入回收区，返回条目 ID。`confirmed_fingerprint` 为用户确认时页面展示的指纹。
pub fn trash_session(ctx: &mut WorkerCtx, agent: Agent, native_id: &str, confirmed_fingerprint: &str) -> Result<String> {
    trash_with(ctx, agent, native_id, confirmed_fingerprint, &no_hook)
}

/// 还原回收区条目，返回会话所属 agent(调用方据此触发同步)。
pub fn restore(ctx: &mut WorkerCtx, id: &str) -> Result<Agent> {
    restore_with(ctx, id, &no_hook)
}

/// 彻底删除回收区条目。
pub fn purge(ctx: &mut WorkerCtx, id: &str) -> Result<()> {
    purge_with(ctx, id, &no_hook)
}

/// 对需要处理的条目按清单记录的原操作类型重新执行。
pub fn retry(ctx: &mut WorkerCtx, id: &str) -> Result<()> {
    let dir = entry_dir(ctx, id)?;
    let mut m = read_manifest(&dir)?;
    if m.state != State::NeedsAttention {
        return Err(conflict(tr("该条目不需要重试", "This entry does not need a retry")));
    }
    check_manifest_paths(ctx, &m)?;
    m.error = None;
    match m.op {
        Op::Trash => {
            m.state = State::Pending;
            write_manifest(&dir, &m)?;
            run_trash(ctx, &dir, &mut m, &no_hook).map(|_| ())
        }
        Op::Restore => {
            check_originals_free(&m)?;
            m.state = State::Restoring;
            write_manifest(&dir, &m)?;
            run_restore(ctx, &dir, &mut m, &no_hook).map(|_| ())
        }
        Op::Purge => {
            if let Err(e) = check_no_new_conversation(&m) {
                // 能查到新对话说明线程仍在 Codex 中、此前没有删掉：退回“在回收区”，可以还原后重新确认。
                m.op = Op::Trash;
                commit_trashed(ctx, &dir, &mut m)?;
                return Err(e);
            }
            m.state = State::Purging;
            write_manifest(&dir, &m)?;
            run_purge(ctx, &dir, &mut m, &no_hook)
        }
    }
}

/// 启动对账：按清单状态幂等地补完或撤销未完成的操作，可重复执行。
pub fn reconcile(ctx: &mut WorkerCtx) -> ReconcileReport {
    let mut report = ReconcileReport::default();
    let mut seen = std::collections::HashSet::new();
    let trash_dir = ctx.paths.trash_dir();
    // 目录枚举完整时才清理孤立的索引条目，避免把“读不到”当成“已不存在”。
    let mut complete = true;
    let mut dirs: Vec<PathBuf> = Vec::new();
    match std::fs::read_dir(&trash_dir) {
        Ok(rd) => {
            for entry in rd {
                match entry {
                    Ok(e) => dirs.push(e.path()),
                    Err(e) => {
                        complete = false;
                        report.errors.push(t!("读取回收区目录失败：{}", "Failed to read the trash directory: {}", e));
                    }
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            complete = false;
            report.errors.push(t!("读取回收区目录失败 {}：{}", "Failed to read the trash directory {}: {}", trash_dir.display(), e));
        }
    }
    for dir in dirs {
        // 先记住枚举到的名字，再判断类型：类型异常的条目不能被当作“已不存在”。
        if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
            seen.insert(name.to_string());
        }
        match dir.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                report.errors.push(t!("{}：不是条目目录，已跳过", "{}: not an entry directory, skipped", dir.display()));
                continue;
            }
            Err(e) => {
                report.errors.push(t!("{}：无法读取条目类型：{}", "{}: cannot read the entry type: {}", dir.display(), e));
                continue;
            }
        }
        report.checked += 1;
        let m = match read_manifest(&dir) {
            Ok(m) => m,
            Err(e) => {
                report.errors.push(t!("{}：{:#}", "{}: {:#}", dir.display(), e));
                continue;
            }
        };
        seen.insert(m.id.clone());
        match reconcile_entry(ctx, &dir, m) {
            Ok(Outcome::Unchanged) => {}
            Ok(Outcome::Repaired) => report.repaired += 1,
            Ok(Outcome::NeedsAttention) => report.needs_attention += 1,
            Err(e) => report.errors.push(t!("{}：{:#}", "{}: {:#}", dir.display(), e)),
        }
    }
    // 条目目录已不存在的索引行：删除，并把仍标为 trashed 的会话改为 missing。
    if !complete {
        return report;
    }
    for row in ctx.index.trash_entries().unwrap_or_default() {
        if !seen.contains(&row.id) {
            let status = ctx.index.get_session(row.agent, &row.native_id).ok().flatten().map(|s| s.status);
            let next = if status.as_deref() == Some(STATUS_TRASHED) { STATUS_MISSING } else { status.as_deref().unwrap_or(STATUS_MISSING) };
            match ctx.index.clear_trash_entry(&row.id, row.agent, &row.native_id, Some(next)) {
                Ok(()) => report.repaired += 1,
                Err(e) => report.errors.push(t!("{}：{:#}", "{}: {:#}", row.id, e)),
            }
        }
    }
    report
}

/// 读取条目清单。
pub fn read_manifest(entry_dir: &Path) -> Result<Manifest> {
    let path = entry_dir.join("manifest.json");
    let bytes = std::fs::read(&path).with_context(|| t!("读取清单失败：{}", "Failed to read the manifest: {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| t!("清单格式错误：{}", "Invalid manifest: {}", path.display()))
}

/// 单个条目的对账结果。
enum Outcome {
    Unchanged,
    Repaired,
    NeedsAttention,
}

fn reconcile_entry(ctx: &mut WorkerCtx, dir: &Path, mut m: Manifest) -> Result<Outcome> {
    match m.state {
        State::Pending => {
            if let Err(e) = check_manifest_paths(ctx, &m).and_then(|()| refresh_actual(dir, &mut m)) {
                mark_needs_attention(ctx, dir, &mut m, format!("{e:#}"))?;
                return Ok(Outcome::NeedsAttention);
            }
            write_manifest(dir, &m)?;
            if m.steps.iter().all(|s| s.applied || is_noop(s)) {
                run_trash(ctx, dir, &mut m, &no_hook)?;
            } else {
                match rollback(ctx, dir, &mut m) {
                    Ok(()) => {
                        if !discard_after_rollback(ctx, dir, &mut m)? {
                            return Ok(Outcome::NeedsAttention);
                        }
                    }
                    Err(e) => {
                        mark_needs_attention(ctx, dir, &mut m, t!("撤销失败：{:#}", "Rollback failed: {:#}", e))?;
                        return Ok(Outcome::NeedsAttention);
                    }
                }
            }
            Ok(Outcome::Repaired)
        }
        State::Applied => {
            commit_trashed(ctx, dir, &mut m)?;
            Ok(Outcome::Repaired)
        }
        State::Trashed => {
            let row_ok = ctx.index.trash_entries()?.iter().any(|r| r.id == m.id && r.state == State::Trashed.as_str());
            let status = ctx.index.get_session(m.session.agent, &m.session.native_id)?.map(|s| s.status);
            if row_ok && status.as_deref().is_none_or(|s| s == STATUS_TRASHED) {
                return Ok(Outcome::Unchanged);
            }
            commit_trashed(ctx, dir, &mut m)?;
            Ok(Outcome::Repaired)
        }
        State::Restoring => {
            if let Err(e) = check_manifest_paths(ctx, &m).and_then(|()| refresh_actual(dir, &mut m)) {
                mark_needs_attention(ctx, dir, &mut m, format!("{e:#}"))?;
                return Ok(Outcome::NeedsAttention);
            }
            write_manifest(dir, &m)?;
            run_restore(ctx, dir, &mut m, &no_hook)?;
            Ok(Outcome::Repaired)
        }
        State::Restored => {
            finish_restore(ctx, dir, &m)?;
            Ok(Outcome::Repaired)
        }
        State::Purging => {
            run_purge(ctx, dir, &mut m, &no_hook)?;
            Ok(Outcome::Repaired)
        }
        State::Purged => {
            finish_purge(ctx, dir, &m)?;
            Ok(Outcome::Repaired)
        }
        State::NeedsAttention => {
            ctx.index.apply_trash_entry(&row(&m), STATUS_TRASHED)?;
            Ok(Outcome::NeedsAttention)
        }
    }
}

fn trash_with(ctx: &mut WorkerCtx, agent: Agent, native_id: &str, confirmed: &str, hook: Hook) -> Result<String> {
    let indexed = ctx.index.get_session(agent, native_id)?.ok_or_else(|| anyhow!(tr("索引中没有该会话", "The session is not in the index")))?;
    if indexed.status == STATUS_TRASHED {
        return Err(conflict(tr("该会话已在回收区", "The session is already in the trash")));
    }
    let source = source_for(&ctx.sources, agent).ok_or_else(|| anyhow!(t!("未知的 agent：{}", "Unknown agent: {}", agent)))?;
    let plan = source.trash_plan(&indexed.meta)?.ok_or_else(|| unsupported(agent))?;
    let steps = if indexed.status == STATUS_MISSING {
        // 原始数据已不存在，只把索引中的会话移入回收区。
        Vec::new()
    } else {
        let current = source.scan()?.into_iter().find(|s| s.native_id == native_id).map(|s| s.fingerprint);
        if current.as_deref() != Some(confirmed) {
            let WorkerCtx { index, sources, .. } = ctx;
            if let Some(src) = source_for(sources, agent) {
                sync_agent(index, src, &|_, _| {});
            }
            return Err(conflict(tr("会话在确认后有更新，请重新确认", "The session changed after you confirmed; confirm again")));
        }
        let home = ctx.config.read().map_err(|_| anyhow!(tr("配置锁中毒", "Config lock poisoned")))?.agent(agent).home.clone();
        let plan = TrashPlan { steps: plan.steps };
        validate_plan(&plan, &home)?;
        plan.steps
    };
    // 仍在 Codex 中打开的线程无法归档(codex archive 只报 failed to archive session)：在改动任何数据前说明原因。
    for kind in &steps {
        if let StepKind::CodexArchive { thread_id, .. } = kind
            && codex_thread_running(ctx, thread_id)?
        {
            return Err(conflict(tr(
                "这个 Codex 会话正在运行(在 Codex 中仍打开着)，请先在 Codex 中退出该会话，再移入回收区",
                "This Codex session is still open in Codex. Exit it there first, then move it to the trash",
            )));
        }
    }

    let short: String = native_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    let id = format!("{}-{}-{short}", now_ms(), agent.as_str());
    let trash_dir = ctx.paths.trash_dir();
    let dir = trash_dir.join(&id);
    std::fs::create_dir_all(dir.join("payload")).with_context(|| t!("创建回收区目录失败：{}", "Failed to create the trash directory: {}", dir.display()))?;
    fsync_dir(&trash_dir)?;
    let mut m = Manifest {
        id: id.clone(),
        op: Op::Trash,
        state: State::Pending,
        session: ManifestSession {
            agent,
            native_id: native_id.to_string(),
            title: indexed.meta.title.clone(),
            cwd: indexed.meta.cwd.clone(),
            fingerprint: confirmed.to_string(),
        },
        steps: steps.into_iter().map(|kind| StepRecord { kind, applied: false, pre_archived: None, no_rollout: false }).collect(),
        trashed_at: now_ms(),
        error: None,
    };
    for step in &mut m.steps {
        if let StepKind::CodexArchive { thread_id, state_db } = &step.kind {
            let not_found = || anyhow!(t!("Codex 线程不存在：{}", "Codex thread not found: {}", thread_id));
            step.pre_archived = Some(codex_archived(state_db, thread_id)?.ok_or_else(not_found)?);
            step.no_rollout = !codex_rollout_exists(state_db, thread_id)?.ok_or_else(not_found)?;
        }
    }
    write_manifest(&dir, &m)?;
    run_trash(ctx, &dir, &mut m, hook)
}

/// 从清单当前状态继续执行移入；失败时撤销本次已完成的步骤。
fn run_trash(ctx: &mut WorkerCtx, dir: &Path, m: &mut Manifest, hook: Hook) -> Result<String> {
    let mut n = 0;
    for i in 0..m.steps.len() {
        if m.steps[i].applied || is_noop(&m.steps[i]) {
            continue;
        }
        if let Err(e) = apply_step(ctx, dir, &mut m.steps[i]) {
            if e.downcast_ref::<Uncertain>().is_some() {
                mark_needs_attention(ctx, dir, m, format!("{e:#}"))?;
                return Err(e);
            }
            checkpoint(hook, Boundary::BeforeRollback)?;
            return match rollback(ctx, dir, m) {
                Ok(()) => {
                    discard_after_rollback(ctx, dir, m)?;
                    Err(e)
                }
                Err(rb) => {
                    mark_needs_attention(ctx, dir, m, t!("{:#}；撤销失败：{:#}", "{:#}; rollback failed: {:#}", e, rb))?;
                    Err(e)
                }
            };
        }
        write_manifest(dir, m)?;
        checkpoint(hook, Boundary::StepDone(n))?;
        n += 1;
    }
    m.state = State::Applied;
    write_manifest(dir, m)?;
    checkpoint(hook, Boundary::Applied)?;
    commit_trashed(ctx, dir, m)?;
    Ok(m.id.clone())
}

fn commit_trashed(ctx: &mut WorkerCtx, dir: &Path, m: &mut Manifest) -> Result<()> {
    m.state = State::Trashed;
    m.error = None;
    ctx.index.apply_trash_entry(&row(m), STATUS_TRASHED)?;
    write_manifest(dir, m)
}

fn restore_with(ctx: &mut WorkerCtx, id: &str, hook: Hook) -> Result<Agent> {
    let dir = entry_dir(ctx, id)?;
    let mut m = read_manifest(&dir)?;
    if m.state != State::Trashed {
        return Err(conflict(tr("该条目当前不能还原", "This entry cannot be restored right now")));
    }
    check_manifest_paths(ctx, &m)?;
    check_originals_free(&m)?;
    m.op = Op::Restore;
    m.state = State::Restoring;
    write_manifest(&dir, &m)?;
    run_restore(ctx, &dir, &mut m, hook)
}

/// 按相反顺序把已移入的步骤还原；失败时进入需要处理状态。
fn run_restore(ctx: &mut WorkerCtx, dir: &Path, m: &mut Manifest, hook: Hook) -> Result<Agent> {
    let mut n = 0;
    for i in (0..m.steps.len()).rev() {
        if !m.steps[i].applied {
            continue;
        }
        if let Err(e) = undo_step(ctx, dir, &mut m.steps[i]) {
            mark_needs_attention(ctx, dir, m, t!("还原失败：{:#}", "Restore failed: {:#}", e))?;
            return Err(e);
        }
        write_manifest(dir, m)?;
        checkpoint(hook, Boundary::StepDone(n))?;
        n += 1;
    }
    m.state = State::Restored;
    write_manifest(dir, m)?;
    checkpoint(hook, Boundary::Restored)?;
    finish_restore(ctx, dir, m)?;
    Ok(m.session.agent)
}

fn finish_restore(ctx: &mut WorkerCtx, dir: &Path, m: &Manifest) -> Result<()> {
    // 没有任何源步骤说明移入时原始会话已不存在，还原后仍是只有索引正文的 missing 会话。
    let status = if m.steps.is_empty() { STATUS_MISSING } else { STATUS_ACTIVE };
    ctx.index.clear_trash_entry(&m.id, m.session.agent, &m.session.native_id, Some(status))?;
    std::fs::remove_dir_all(dir).with_context(|| t!("删除条目目录失败：{}", "Failed to delete the entry directory: {}", dir.display()))
}

fn purge_with(ctx: &mut WorkerCtx, id: &str, hook: Hook) -> Result<()> {
    let dir = entry_dir(ctx, id)?;
    let mut m = read_manifest(&dir)?;
    if m.state != State::Trashed {
        return Err(conflict(tr("该条目当前不能彻底删除", "This entry cannot be deleted permanently right now")));
    }
    check_no_new_conversation(&m)?;
    m.op = Op::Purge;
    m.state = State::Purging;
    write_manifest(&dir, &m)?;
    run_purge(ctx, &dir, &mut m, hook)
}

/// 彻底删除(首次与重试)前、改动清单之前调用：跳过归档的空线程仍留在 Codex 中，移入后可能被继续使用，
/// 出现 rollout 文件时停止，不删除移入后的新内容；条目状态不变，可以还原。
fn check_no_new_conversation(m: &Manifest) -> Result<()> {
    for step in &m.steps {
        if let StepKind::CodexArchive { thread_id, state_db } = &step.kind
            && step.no_rollout
            && codex_rollout_exists(state_db, thread_id)? == Some(true)
        {
            return Err(conflict(t!(
                "Codex 会话 {} 在移入回收区后有了新对话，已停止彻底删除；请还原后重新确认",
                "Codex session {} has a new conversation since it was moved to the trash; permanent deletion stopped. Restore it and confirm again",
                thread_id
            )));
        }
    }
    Ok(())
}

/// 删除 `payload/` 并永久删除 Codex 线程，之后提交索引并删除条目目录。
fn run_purge(ctx: &mut WorkerCtx, dir: &Path, m: &mut Manifest, hook: Hook) -> Result<()> {
    let payload = dir.join("payload");
    if payload.exists() {
        std::fs::remove_dir_all(&payload).with_context(|| t!("删除失败：{}", "Failed to delete: {}", payload.display()))?;
    }
    for step in &m.steps {
        if let StepKind::CodexArchive { thread_id, state_db } = &step.kind
            && codex_archived(state_db, thread_id)?.is_some()
            // Codex CLI 0.172 起，没有交互终端时 delete 必须带 --force(会话需用 UUID 指定)。
            && let Err(e) = run_codex(ctx, state_db, &["delete", "--force", thread_id])
                .and_then(|()| expect_codex_state(state_db, thread_id, None, "delete"))
        {
            mark_needs_attention(ctx, dir, m, t!("彻底删除失败：{:#}", "Permanent deletion failed: {:#}", e))?;
            return Err(e);
        }
    }
    m.state = State::Purged;
    write_manifest(dir, m)?;
    checkpoint(hook, Boundary::Purged)?;
    finish_purge(ctx, dir, m)
}

/// 彻底删除分两级：有源步骤的条目只删 agent 的原始数据，索引中的文字记录保留，会话改为 missing；
/// 没有源步骤的条目(移入时原始会话已不存在)删除的是本工具中的记录，索引行与正文一并删除。
fn finish_purge(ctx: &mut WorkerCtx, dir: &Path, m: &Manifest) -> Result<()> {
    let keep = if m.steps.is_empty() { None } else { Some(STATUS_MISSING) };
    ctx.index.clear_trash_entry(&m.id, m.session.agent, &m.session.native_id, keep)?;
    std::fs::remove_dir_all(dir).with_context(|| t!("删除条目目录失败：{}", "Failed to delete the entry directory: {}", dir.display()))
}

/// 校验计划中的路径：源路径必须是 `home` 下不含 `..` 的绝对路径，
/// 回收区内的目标必须是只含普通组件的相对路径。
pub(crate) fn validate_plan(plan: &TrashPlan, home: &Path) -> Result<()> {
    use std::path::Component;
    // 只含索引的条目没有移动步骤，不需要也不应依赖数据目录仍然存在。
    if !plan.steps.iter().any(|s| matches!(s, StepKind::MovePath { .. })) {
        return Ok(());
    }
    let real_home = std::fs::canonicalize(home).map_err(|e| conflict(t!("无法确认数据目录 {}：{}", "Cannot verify the data directory {}: {}", home.display(), e)))?;
    for step in &plan.steps {
        if let StepKind::MovePath { from, to_rel } = step {
            let from_ok = from.is_absolute()
                && from.components().all(|c| !matches!(c, Component::ParentDir | Component::CurDir))
                && from.starts_with(home)
                && from != home
                && real_parent_within(from, &real_home);
            let to_ok = !to_rel.as_os_str().is_empty() && to_rel.components().all(|c| matches!(c, Component::Normal(_)));
            if !from_ok || !to_ok {
                return Err(conflict(t!(
                    "回收计划包含不安全的路径，已拒绝：{} → {}",
                    "The trash plan contains an unsafe path and was rejected: {} → {}",
                    from.display(),
                    to_rel.display()
                )));
            }
        }
    }
    Ok(())
}

/// `path` 的父目录(不存在时取最近的已存在祖先)解析符号链接后是否仍在 `real_home` 内。
/// `path` 本身若是符号链接，改名只移动链接，不影响其指向的内容。
fn real_parent_within(path: &Path, real_home: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .find(|a| exists(a))
        .and_then(|a| std::fs::canonicalize(a).ok())
        .is_some_and(|real| real.starts_with(real_home))
}

/// 按清单重放(还原、重试、对账)前，用当前配置的数据目录重新校验步骤路径。
fn check_manifest_paths(ctx: &WorkerCtx, m: &Manifest) -> Result<()> {
    let home = ctx.config.read().map_err(|_| anyhow!(tr("配置锁中毒", "Config lock poisoned")))?.agent(m.session.agent).home.clone();
    validate_plan(&TrashPlan { steps: m.steps.iter().map(|s| s.kind.clone()).collect() }, &home)
}

/// `payload/` 中是否还有文件(不计空目录)；无法读取时按“有文件”处理，宁可保留条目。
fn payload_has_files(dir: &Path) -> bool {
    fn walk(p: &Path) -> std::io::Result<bool> {
        for entry in std::fs::read_dir(p)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() || walk(&entry.path())? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    let payload = dir.join("payload");
    exists(&payload) && walk(&payload).unwrap_or(true)
}

/// 回滚成功后删除条目目录；`payload/` 中仍有未记录的文件时保留条目并标为需要处理。
fn discard_after_rollback(ctx: &mut WorkerCtx, dir: &Path, m: &mut Manifest) -> Result<bool> {
    if payload_has_files(dir) {
        mark_needs_attention(ctx, dir, m, tr(
                "撤销后回收区中仍有未记入清单的文件，已保留该条目，请检查后处理",
                "After the rollback, the trash still holds files not recorded in the manifest. The entry was kept; check it before acting",
            )
            .to_string())?;
        return Ok(false);
    }
    std::fs::remove_dir_all(dir)?;
    Ok(true)
}

/// 按相反顺序撤销已生效的移入步骤，每步后更新清单。
fn rollback(ctx: &mut WorkerCtx, dir: &Path, m: &mut Manifest) -> Result<()> {
    for i in (0..m.steps.len()).rev() {
        if m.steps[i].applied {
            undo_step(ctx, dir, &mut m.steps[i])?;
            write_manifest(dir, m)?;
        }
    }
    Ok(())
}

fn mark_needs_attention(ctx: &mut WorkerCtx, dir: &Path, m: &mut Manifest, error: String) -> Result<()> {
    m.state = State::NeedsAttention;
    m.error = Some(error);
    write_manifest(dir, m)?;
    ctx.index.apply_trash_entry(&row(m), STATUS_TRASHED)
}

/// 原本已归档、或没有 rollout 文件(无法归档)的 Codex 线程不需要做任何事。
fn is_noop(step: &StepRecord) -> bool {
    matches!(step.kind, StepKind::CodexArchive { .. }) && (step.pre_archived == Some(true) || step.no_rollout)
}

fn apply_step(ctx: &WorkerCtx, dir: &Path, step: &mut StepRecord) -> Result<()> {
    match &step.kind {
        StepKind::MovePath { from, to_rel } => move_path(from, &dir.join("payload").join(to_rel))?,
        StepKind::CodexArchive { thread_id, state_db } => {
            run_codex(ctx, state_db, &["archive", thread_id])?;
            // 命令已返回成功：此后的不一致说明操作可能作用在别处，不能当作“未执行”回滚。
            expect_codex_state(state_db, thread_id, Some(true), "archive").map_err(|e| Uncertain(format!("{e:#}")))?;
        }
    }
    step.applied = true;
    Ok(())
}

fn undo_step(ctx: &WorkerCtx, dir: &Path, step: &mut StepRecord) -> Result<()> {
    match &step.kind {
        StepKind::MovePath { from, to_rel } => move_path(&dir.join("payload").join(to_rel), from)?,
        StepKind::CodexArchive { thread_id, state_db } => {
            run_codex(ctx, state_db, &["unarchive", thread_id])?;
            expect_codex_state(state_db, thread_id, Some(false), "unarchive")?;
        }
    }
    step.applied = false;
    Ok(())
}

/// 按实际文件与归档状态修正清单中的步骤状态；无法判断时返回错误。
fn refresh_actual(dir: &Path, m: &mut Manifest) -> Result<()> {
    for step in &mut m.steps {
        match &step.kind {
            StepKind::MovePath { from, to_rel } => {
                let to = dir.join("payload").join(to_rel);
                step.applied = match (exists(from), exists(&to)) {
                    (true, false) => false,
                    (false, true) => true,
                    (true, true) => bail!("{}", t!("原路径与回收区中同时存在：{}", "Exists both at the original path and in the trash: {}", from.display())),
                    (false, false) => bail!("{}", t!("原路径与回收区中都不存在：{}", "Missing both at the original path and in the trash: {}", from.display())),
                };
            }
            StepKind::CodexArchive { thread_id, state_db } => {
                if is_noop(step) {
                    continue;
                }
                step.applied = codex_archived(state_db, thread_id)?.ok_or_else(|| anyhow!(t!("Codex 线程不存在：{}", "Codex thread not found: {}", thread_id)))?;
            }
        }
    }
    Ok(())
}

/// 还原前确认所有已移入路径的原位置都空着。
fn check_originals_free(m: &Manifest) -> Result<()> {
    for step in &m.steps {
        if let StepKind::MovePath { from, .. } = &step.kind
            && step.applied
            && exists(from)
        {
            return Err(conflict(t!("原路径已存在，无法还原：{}", "The original path already exists, cannot restore: {}", from.display())));
        }
    }
    Ok(())
}

/// 同卷移动路径；目标已存在或跨卷时拒绝。
fn move_path(from: &Path, to: &Path) -> Result<()> {
    if !exists(from) {
        bail!("{}", t!("路径不存在：{}", "Path does not exist: {}", from.display()));
    }
    if exists(to) {
        bail!("{}", t!("原路径已存在：{}", "The original path already exists: {}", to.display()));
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(from, to).map_err(|e| {
        if e.kind() == std::io::ErrorKind::CrossesDevices {
            anyhow!(t!("不支持跨卷移动：{} → {}", "Moving across volumes is not supported: {} → {}", from.display(), to.display()))
        } else {
            anyhow!(t!("移动失败 {} → {}：{}", "Move failed {} → {}: {}", from.display(), to.display(), e))
        }
    })?;
    // 改名已经生效：目录落盘失败不能当作移动失败，否则清单会记成“未移动”而回滚时跳过它。
    if let Some(parent) = to.parent() {
        let _ = fsync_dir(parent);
    }
    Ok(())
}

/// 路径本身是否存在(不跟随符号链接)。
fn exists(p: &Path) -> bool {
    p.symlink_metadata().is_ok()
}

fn entry_dir(ctx: &WorkerCtx, id: &str) -> Result<PathBuf> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!(tr("回收区条目不存在", "The trash entry does not exist"));
    }
    let dir = ctx.paths.trash_dir().join(id);
    if !dir.is_dir() {
        bail!(tr("回收区条目不存在", "The trash entry does not exist"));
    }
    Ok(dir)
}

/// 原子替换清单：先写临时文件并落盘，再改名覆盖，最后落盘目录。
fn write_manifest(dir: &Path, m: &Manifest) -> Result<()> {
    use std::io::Write;
    let tmp = dir.join("manifest.json.tmp");
    {
        let mut f = std::fs::File::create(&tmp).with_context(|| t!("写入清单失败：{}", "Failed to write the manifest: {}", tmp.display()))?;
        f.write_all(&serde_json::to_vec_pretty(m)?)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, dir.join("manifest.json"))?;
    fsync_dir(dir)
}

fn fsync_dir(dir: &Path) -> Result<()> {
    std::fs::File::open(dir)
        .and_then(|f| f.sync_all())
        .with_context(|| t!("落盘目录失败：{}", "Failed to sync the directory to disk: {}", dir.display()))
}

fn checkpoint(hook: Hook, b: Boundary) -> Result<()> {
    match hook(b) {
        Flow::Continue => Ok(()),
        Flow::Crash => bail!("{}", t!("模拟中断：{:?}", "Simulated interruption: {:?}", b)),
    }
}

fn row(m: &Manifest) -> TrashEntryRow {
    TrashEntryRow {
        id: m.id.clone(),
        agent: m.session.agent,
        native_id: m.session.native_id.clone(),
        title: m.session.title.clone(),
        cwd: m.session.cwd.clone(),
        state: m.state.as_str().to_string(),
        trashed_at: m.trashed_at,
    }
}

fn unsupported(agent: Agent) -> anyhow::Error {
    let name = agent.display_name();
    conflict(t!("{} 会话请在 {} 中删除(本工具不支持删除)", "Delete {} sessions in {}; deleting them here is not supported", name, name))
}

/// 只读查询 Codex 线程的归档状态；线程不存在时返回 None。
fn codex_archived(state_db: &Path, thread_id: &str) -> Result<Option<bool>> {
    let conn = open_ro(state_db)?;
    Ok(conn.query_row("SELECT archived FROM threads WHERE id = ?1", [thread_id], |r| r.get::<_, bool>(0)).optional()?)
}

/// Codex 打开线程时在 `<CODEX_HOME>/thread-writer-locks/<线程 ID>.lock` 持有写入锁，退出后锁文件删除
/// (2026年12月1日本机观察：目录中现存的锁文件都被运行中的 Codex 进程占用)。只检查文件是否存在。
fn codex_thread_running(ctx: &WorkerCtx, thread_id: &str) -> Result<bool> {
    let home = ctx.config.read().map_err(|_| anyhow!(tr("配置锁中毒", "Config lock poisoned")))?.agent(Agent::Codex).home.clone();
    Ok(home.join("thread-writer-locks").join(format!("{thread_id}.lock")).exists())
}

/// 只读查询 Codex 线程的 rollout 文件是否存在；线程不存在时返回 None。
fn codex_rollout_exists(state_db: &Path, thread_id: &str) -> Result<Option<bool>> {
    let conn = open_ro(state_db)?;
    let path: Option<String> = conn.query_row("SELECT rollout_path FROM threads WHERE id = ?1", [thread_id], |r| r.get(0)).optional()?;
    Ok(path.map(|p| Path::new(&p).exists()))
}

/// 原生命令已返回成功、但结果无法确认的错误：不能回滚，只能保留清单待人工处理。
#[derive(Debug)]
struct Uncertain(String);

impl std::fmt::Display for Uncertain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Uncertain {}

/// 原生命令返回成功后，只读回读本工具所用状态库中的实际状态；不一致说明命令作用在了别的数据目录。
fn expect_codex_state(state_db: &Path, thread_id: &str, expected: Option<bool>, action: &str) -> Result<()> {
    let actual = codex_archived(state_db, thread_id)?;
    if actual != expected {
        bail!(
            "{}",
            t!(
                "codex {} 返回成功，但状态库 {} 中线程 {} 的状态没有变化，请确认 Codex 的数据目录与本工具配置一致",
                "codex {} reported success, but thread {2} in the state database {1} did not change. Check that the Codex data directory matches this tool's config",
                action,
                state_db.display(),
                thread_id
            )
        );
    }
    Ok(())
}

/// 以配置中的 Codex 数据目录(`CODEX_HOME`)执行 Codex 命令。
/// 执行前确认原生命令会使用 `state_db`：它必须是当前配置数据目录下的最新状态库，
/// 且 Codex 配置没有用 `sqlite_home` 指向别处。无法确认时拒绝执行。
fn codex_guard(home: &Path, state_db: &Path) -> Result<()> {
    let current = crate::sources::codex::latest_db(home, "state")?;
    if current.as_deref() != Some(state_db) {
        return Err(conflict(t!(
            "Codex 状态库已变化(清单记录 {}，当前为 {})，为避免改动其他数据已停止，请检查 Codex 数据目录",
            "The Codex state database changed (manifest: {}, now: {}). Stopped to avoid changing other data; check the Codex data directory",
            state_db.display(),
            current.map(|p| p.display().to_string()).unwrap_or_else(|| tr("无", "none").into())
        )));
    }
    let config_path = home.join("config.toml");
    let text = match std::fs::read_to_string(&config_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(conflict(t!("无法读取 Codex 配置 {}：{}", "Cannot read the Codex config {}: {}", config_path.display(), e))),
    };
    let doc: toml::Table = text.parse().map_err(|_| conflict(t!("无法解析 Codex 配置 {}", "Cannot parse the Codex config {}", config_path.display())))?;
    if let Some(value) = doc.get("sqlite_home") {
        let configured = value.as_str().map(|v| crate::config::expand_tilde(Path::new(v)));
        let configured = configured.map(|p| if p.is_absolute() { p } else { home.join(p) });
        if configured.as_deref() != state_db.parent() {
            return Err(conflict(t!(
                "Codex 配置了 sqlite_home，与本工具读取的状态库 {} 不一致，已停止",
                "Codex sets sqlite_home, which does not match the state database {} read by this tool. Stopped",
                state_db.display()
            )));
        }
    }
    Ok(())
}

/// 以配置中的 Codex 数据目录执行 Codex 命令，并把状态库目录绑定为 `state_db` 所在目录。
fn run_codex(ctx: &WorkerCtx, state_db: &Path, args: &[&str]) -> Result<()> {
    let (bin, home) = {
        let config = ctx.config.read().map_err(|_| anyhow!(tr("配置锁中毒", "Config lock poisoned")))?;
        let codex = config.agent(Agent::Codex);
        (codex.bin.clone(), codex.home.clone())
    };
    codex_guard(&home, state_db)?;
    let bin = resolve_bin(&bin, &std::env::var_os("PATH").unwrap_or_default(), Agent::Codex.display_name())?;
    let out = std::process::Command::new(&bin)
        .args(args)
        .env("CODEX_HOME", &home)
        .env("CODEX_SQLITE_HOME", state_db.parent().unwrap_or(&home))
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| t!("执行失败：{}", "Failed to run: {}", bin.display()))?;
    if !out.status.success() {
        bail!("{}", t!("codex {} 执行失败：{}", "codex {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
