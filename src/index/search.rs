//! 搜索(方案第 9 节)：三字及以上的词走 FTS5 trigram，短词回退 LIKE，各词取交集。
//! 有关键词时默认按相关度排序：每个词按命中位置得分，加上按最后更新时间衰减的时间分。

use anyhow::Result;
use rusqlite::types::Value;
use serde::Serialize;

use super::{Index, SESSION_COLUMNS, STATUS_ACTIVE, STATUS_MISSING, indexed_session_from_row, now_ms};
use crate::model::{Agent, SessionMeta};

/// 查询字符串最多保留的字符数。
pub const MAX_QUERY_CHARS: usize = 200;
/// 每页默认条数。
pub const DEFAULT_LIMIT: u32 = 50;
/// 每页最多条数。
pub const MAX_LIMIT: u32 = 200;
/// “选择全部符合条件的”一次最多取回的会话数，与批量清理的上限相同。
pub const MATCHING_LIMIT: u32 = 1000;
/// 摘要中命中位置前后各保留的字符数。
const SNIPPET_RADIUS: usize = 60;
/// 回退到首条提问时保留的字符数。
const FALLBACK_CHARS: usize = 120;
/// 时间分的满分：刚更新的会话得满分。
const TIME_SCORE_MAX: f64 = 30.0;
/// 时间分减半所需的天数。
const TIME_HALF_LIFE_DAYS: f64 = 14.0;
const DAY_MS: f64 = 86_400_000.0;

/// 有关键词时的排序方式；没有关键词时总是按最后更新时间倒序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchSort {
    /// 命中分加时间分，从高到低。
    #[default]
    Relevance,
    /// 最后更新时间倒序。
    Updated,
}

/// 一个词在会话中最好的命中位置；按档位从低到高声明，派生的顺序即档位高低。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchField {
    /// 系统消息(机器注入的内容)，或判定命中却归不到其他位置。
    Other,
    /// AI 回复。
    Assistant,
    /// 用户输入(首条提问之外)。
    User,
    /// 首条提问；标题由首条提问截取时，标题命中也算这里。
    FirstPrompt,
    /// 标题。
    Title,
}

impl MatchField {
    /// SQL 档位编号(`tier_sql` 的结果，0–4)对应的命中位置。
    fn from_tier(tier: i64) -> Self {
        match tier {
            4 => MatchField::Title,
            3 => MatchField::FirstPrompt,
            2 => MatchField::User,
            1 => MatchField::Assistant,
            _ => MatchField::Other,
        }
    }

    /// 该位置的命中分。
    fn score(self) -> f64 {
        match self {
            MatchField::Title => 100.0,
            MatchField::FirstPrompt => 60.0,
            MatchField::User => 40.0,
            MatchField::Assistant => 10.0,
            MatchField::Other => 1.0,
        }
    }
}

/// 时间分：`TIME_SCORE_MAX` × 0.5^(距最后更新的天数 / `TIME_HALF_LIFE_DAYS`)；没有更新时间为 0，未来时间按刚更新算。
fn time_score(updated_at: Option<i64>, now: i64) -> f64 {
    let Some(t) = updated_at else { return 0.0 };
    let days = (now - t).max(0) as f64 / DAY_MS;
    TIME_SCORE_MAX * 0.5f64.powf(days / TIME_HALF_LIFE_DAYS)
}

/// 一个词的命中档位(0–4，见 `MatchField::from_tier`)的 SQL 表达式与它按顺序使用的参数。
/// 别名命中按标题计；标题去掉末尾“…”后是首条提问的开头时，视为由首条提问截取，标题命中按首条提问计。
fn tier_sql(term: &str) -> (String, Vec<Value>) {
    let pat = Value::Text(like_pattern(term));
    let (msg_cond, msg_param) = if uses_fts(term) {
        ("m.id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?)", Value::Text(fts_literal(term)))
    } else {
        ("m.text LIKE ? ESCAPE '\\'", pat.clone())
    };
    let sql = format!(
        "CASE \
         WHEN s.alias LIKE ? ESCAPE '\\' OR (s.title LIKE ? ESCAPE '\\' AND NOT (s.title != '' AND \
              substr(s.first_prompt, 1, length(rtrim(s.title, '…'))) = rtrim(s.title, '…'))) THEN 4 \
         WHEN s.title LIKE ? ESCAPE '\\' OR s.first_prompt LIKE ? ESCAPE '\\' THEN 3 \
         WHEN EXISTS (SELECT 1 FROM messages m WHERE m.session_id = s.id AND m.role = 'user' AND {msg_cond}) THEN 2 \
         WHEN EXISTS (SELECT 1 FROM messages m WHERE m.session_id = s.id AND m.role = 'assistant' AND {msg_cond}) THEN 1 \
         ELSE 0 END"
    );
    (sql, vec![pat.clone(), pat.clone(), pat.clone(), pat, msg_param.clone(), msg_param])
}

/// 搜索条件。
#[derive(Debug, Clone, PartialEq)]
pub struct SearchQuery {
    pub q: String,
    pub agents: Vec<Agent>,
    pub cwd: Option<String>,
    pub days: Option<u32>,
    pub include_subagents: bool,
    pub statuses: Vec<String>,
    pub sort: SearchSort,
    pub offset: u32,
    pub limit: u32,
}

impl Default for SearchQuery {
    fn default() -> Self {
        SearchQuery {
            q: String::new(),
            agents: Vec::new(),
            cwd: None,
            days: None,
            include_subagents: false,
            statuses: vec![STATUS_ACTIVE.to_string(), STATUS_MISSING.to_string()],
            sort: SearchSort::default(),
            offset: 0,
            limit: DEFAULT_LIMIT,
        }
    }
}

/// 命中摘要；`highlights` 为按字符计的 `[起, 止)` 区间。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snippet {
    pub text: String,
    pub highlights: Vec<(usize, usize)>,
}

/// 一条搜索结果。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SearchHit {
    pub meta: SessionMeta,
    pub status: String,
    pub snippet: Snippet,
    /// 各词命中位置中最好的一个；没有关键词时为 None。
    #[serde(rename = "match")]
    pub matched: Option<MatchField>,
    /// 本工具中的别名。
    pub alias: Option<String>,
    /// 会话指纹；批量移入回收区时作为用户确认时的版本。
    pub fingerprint: String,
}

/// 一页搜索结果。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SearchPage {
    pub total: u64,
    pub items: Vec<SearchHit>,
}

/// 切分查询词：按空白切分，双引号内为一个词；查询先截断到 `MAX_QUERY_CHARS` 个字符。
pub fn parse_terms(q: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let flush = |cur: &mut String, terms: &mut Vec<String>| {
        if !cur.is_empty() {
            terms.push(std::mem::take(cur));
        }
    };
    for c in q.chars().take(MAX_QUERY_CHARS) {
        if c == '"' {
            flush(&mut cur, &mut terms);
            quoted = !quoted;
        } else if c.is_whitespace() && !quoted {
            flush(&mut cur, &mut terms);
        } else {
            cur.push(c);
        }
    }
    flush(&mut cur, &mut terms);
    terms
}

/// 把用户输入转成 FTS5 字面量，避免被解释为查询语法。
pub fn fts_literal(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

/// 生成 `LIKE '%…%' ESCAPE '\'` 的匹配串，转义 `\`、`%`、`_`。
pub fn like_pattern(term: &str) -> String {
    let mut out = String::with_capacity(term.len() + 2);
    out.push('%');
    for c in term.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// 词长达到 trigram 下限时走 FTS，否则走 LIKE。
fn uses_fts(term: &str) -> bool {
    term.chars().count() >= 3
}

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(", ")
}

/// 每个关键词一个条件(各词都要命中)：3 个字符及以上走 trigram FTS(并匹配别名)，短词走 LIKE。
/// 会话搜索与批量清理共用，命中规则一致。
fn keyword_conditions(terms: &[String], conds: &mut Vec<String>, params: &mut Vec<Value>) {
    for term in terms {
        if uses_fts(term) {
            // 别名不在全文索引里，用 LIKE 匹配。
            conds.push(
                "(s.id IN (SELECT rowid FROM sessions_fts WHERE sessions_fts MATCH ?) \
                 OR s.id IN (SELECT m.session_id FROM messages m WHERE m.id IN \
                    (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?)) \
                 OR s.alias LIKE ? ESCAPE '\\')"
                    .to_string(),
            );
            let lit = fts_literal(term);
            params.push(Value::Text(lit.clone()));
            params.push(Value::Text(lit));
            params.push(Value::Text(like_pattern(term)));
        } else {
            conds.push(
                "(s.title LIKE ? ESCAPE '\\' OR s.first_prompt LIKE ? ESCAPE '\\' OR s.alias LIKE ? ESCAPE '\\' \
                 OR EXISTS (SELECT 1 FROM messages m WHERE m.session_id = s.id AND m.text LIKE ? ESCAPE '\\'))"
                    .to_string(),
            );
            let pat = like_pattern(term);
            params.extend(std::iter::repeat_n(Value::Text(pat), 4));
        }
    }
}

/// 按搜索条件生成 `sessions s` 的 WHERE 子句与参数；`search` 与 `matching` 共用，命中判断一致。
fn search_conditions(query: &SearchQuery, terms: &[String]) -> (String, Vec<Value>) {
    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<Value> = Vec::new();

    if !query.statuses.is_empty() {
        conds.push(format!("s.status IN ({})", placeholders(query.statuses.len())));
        params.extend(query.statuses.iter().map(|s| Value::Text(s.clone())));
    }
    if !query.agents.is_empty() {
        conds.push(format!("s.agent IN ({})", placeholders(query.agents.len())));
        params.extend(query.agents.iter().map(|a| Value::Text(a.as_str().to_string())));
    }
    if let Some(cwd) = query.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        conds.push("s.cwd LIKE ? ESCAPE '\\'".to_string());
        params.push(Value::Text(like_pattern(cwd)));
    }
    if let Some(days) = query.days {
        conds.push("s.updated_at >= ?".to_string());
        params.push(Value::Integer(now_ms() - i64::from(days) * 86_400_000));
    }
    if !query.include_subagents {
        conds.push("s.is_subagent = 0".to_string());
    }
    keyword_conditions(terms, &mut conds, &mut params);
    let where_sql = if conds.is_empty() { "1 = 1".to_string() } else { conds.join(" AND ") };
    (where_sql, params)
}

impl Index {
    /// 按条件搜索会话并分页返回：没有关键词时按最后更新时间倒序；有关键词时按 `query.sort` 排序，
    /// 相关度 = 各词命中分之和 + 时间分。命中判断与总数不受排序方式影响。
    pub fn search(&self, query: &SearchQuery) -> Result<SearchPage> {
        let terms = parse_terms(&query.q);
        let (where_sql, params) = search_conditions(query, &terms);
        let conn = self.conn();
        let limit = query.limit.clamp(1, MAX_LIMIT);
        // 计数、排序候选、当页会话与摘要分几条语句读取，放在同一个读事务里，看到的是同一份索引快照；
        // 否则同步或彻底删除在两次读取之间提交时，候选行可能已不存在。事务只读，结束时回滚即可。
        let _snapshot = conn.unchecked_transaction()?;

        if terms.is_empty() {
            let total: i64 = conn.query_row(
                &format!("SELECT count(*) FROM sessions s WHERE {where_sql}"),
                rusqlite::params_from_iter(params.iter()),
                |r| r.get(0),
            )?;
            let mut page_params = params.clone();
            page_params.push(Value::Integer(i64::from(limit)));
            page_params.push(Value::Integer(i64::from(query.offset)));
            let sql = format!(
                "SELECT {SESSION_COLUMNS}, s.id FROM sessions s WHERE {where_sql}
                 ORDER BY s.updated_at IS NULL, s.updated_at DESC, s.id DESC LIMIT ? OFFSET ?"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(page_params.iter()), |r| {
                Ok((indexed_session_from_row(r)?, r.get::<_, i64>(20)?))
            })?;
            let mut items = Vec::new();
            for row in rows {
                let (session, row_id) = row?;
                let snippet = self.snippet_for(row_id, &terms, &session.meta.first_prompt)?;
                items.push(SearchHit { meta: session.meta, status: session.status, snippet, matched: None, alias: session.alias, fingerprint: session.fingerprint });
            }
            return Ok(SearchPage { total: total as u64, items });
        }

        // 有关键词：取出全部命中会话的各词档位，在 Rust 中加时间分、排序和分页
        // (rusqlite 内置的 SQLite 没有开启数学函数，SQL 中算不了时间分)。
        let mut select_params: Vec<Value> = Vec::new();
        let mut tier_cols: Vec<String> = Vec::new();
        for term in &terms {
            let (sql, p) = tier_sql(term);
            tier_cols.push(sql);
            select_params.extend(p);
        }
        select_params.extend(params);
        let sql = format!("SELECT s.id, s.updated_at, {} FROM sessions s WHERE {where_sql}", tier_cols.join(", "));
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(select_params.iter()), |r| {
            let tiers = (0..terms.len()).map(|i| r.get::<_, i64>(2 + i).map(MatchField::from_tier)).collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?, tiers))
        })?;
        let now = now_ms();
        // (总分, 最后更新时间, 会话行 id, 最好的命中位置)
        let mut ranked: Vec<(f64, Option<i64>, i64, MatchField)> = Vec::new();
        for row in rows {
            let (id, updated_at, tiers) = row?;
            let hit: f64 = tiers.iter().map(|t| t.score()).sum();
            let best = tiers.iter().copied().max().unwrap_or(MatchField::Other);
            ranked.push((hit + time_score(updated_at, now), updated_at, id, best));
        }
        // 最后更新时间倒序时空值在后(Some 大于 None)，再按会话行 id 倒序，保证分页稳定。
        let by_time = |a: &(f64, Option<i64>, i64, MatchField), b: &(f64, Option<i64>, i64, MatchField)| b.1.cmp(&a.1).then(b.2.cmp(&a.2));
        match query.sort {
            SearchSort::Relevance => ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| by_time(a, b))),
            SearchSort::Updated => ranked.sort_by(by_time),
        }

        let mut items = Vec::new();
        for &(_, _, id, best) in ranked.iter().skip(query.offset as usize).take(limit as usize) {
            let session = conn.query_row(&format!("SELECT {SESSION_COLUMNS} FROM sessions s WHERE s.id = ?"), [id], indexed_session_from_row)?;
            let snippet = self.snippet_for(id, &terms, &session.meta.first_prompt)?;
            items.push(SearchHit {
                meta: session.meta,
                status: session.status,
                snippet,
                matched: Some(best),
                alias: session.alias,
                fingerprint: session.fingerprint,
            });
        }
        Ok(SearchPage { total: ranked.len() as u64, items })
    }

    /// 按与 `search` 相同的条件列出全部命中的会话(忽略排序与分页)，按最后更新倒序，
    /// 返回 (总数, 最多 `MATCHING_LIMIT` 个会话)。用于“选择全部符合条件的”，不生成摘要。
    pub fn matching(&self, query: &SearchQuery) -> Result<(u64, Vec<super::IndexedSession>)> {
        let terms = parse_terms(&query.q);
        let (where_sql, params) = search_conditions(query, &terms);
        let conn = self.conn();
        // 计数与列表在同一个只读事务中读取，看到同一份索引快照。
        let _snapshot = conn.unchecked_transaction()?;
        let total: i64 =
            conn.query_row(&format!("SELECT count(*) FROM sessions s WHERE {where_sql}"), rusqlite::params_from_iter(params.iter()), |r| r.get(0))?;
        let mut list_params = params;
        list_params.push(Value::Integer(i64::from(MATCHING_LIMIT)));
        let sql = format!(
            "SELECT {SESSION_COLUMNS} FROM sessions s WHERE {where_sql}
             ORDER BY s.updated_at IS NULL, s.updated_at DESC, s.id DESC LIMIT ?"
        );
        let mut stmt = conn.prepare(&sql)?;
        let items = stmt.query_map(rusqlite::params_from_iter(list_params.iter()), indexed_session_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((total as u64, items))
    }

    /// 取命中的正文生成摘要：先找用户输入，其次 AI 回复，再次系统消息，同类取最早一条；
    /// 正文都不命中时回退到首条提问。
    fn snippet_for(&self, session_row_id: i64, terms: &[String], first_prompt: &str) -> Result<Snippet> {
        let needles: Vec<Vec<char>> = terms.iter().map(|t| t.chars().collect()).collect();
        if !terms.is_empty() {
            let cond = vec!["text LIKE ? ESCAPE '\\'"; terms.len()].join(" OR ");
            let sql = format!("SELECT text FROM messages WHERE session_id = ? AND ({cond}) ORDER BY CASE role WHEN 'user' THEN 0 WHEN 'assistant' THEN 1 ELSE 2 END, seq LIMIT 1");
            let mut params = vec![Value::Integer(session_row_id)];
            params.extend(terms.iter().map(|t| Value::Text(like_pattern(t))));
            let text: Option<String> = self
                .conn()
                .query_row(&sql, rusqlite::params_from_iter(params.iter()), |r| r.get(0))
                .ok();
            if let Some(text) = text {
                let hay: Vec<char> = text.chars().collect();
                if let Some((pos, len)) = needles.iter().filter_map(|n| find_ci(&hay, n, 0).map(|p| (p, n.len()))).min() {
                    let start = pos.saturating_sub(SNIPPET_RADIUS);
                    let end = (pos + len + SNIPPET_RADIUS).min(hay.len());
                    return Ok(build_snippet(&hay, start, end, &needles));
                }
            }
        }
        let hay: Vec<char> = first_prompt.chars().collect();
        Ok(build_snippet(&hay, 0, hay.len().min(FALLBACK_CHARS), &needles))
    }
}

/// 在 `hay[from..]` 中不区分大小写地查找 `needle`，返回字符下标。
fn find_ci(hay: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&i| {
        hay[i..i + needle.len()].iter().zip(needle).all(|(a, b)| a.to_lowercase().eq(b.to_lowercase()))
    })
}

/// 截取 `hay[start..end]`，两端被截断时加“…”，并标出窗口内全部命中区间。
fn build_snippet(hay: &[char], start: usize, end: usize, needles: &[Vec<char>]) -> Snippet {
    let lead = usize::from(start > 0);
    let mut text = String::new();
    if start > 0 {
        text.push('…');
    }
    text.extend(hay[start..end].iter().map(|&c| if c.is_control() { ' ' } else { c }));
    if end < hay.len() {
        text.push('…');
    }
    let window = &hay[start..end];
    let mut highlights: Vec<(usize, usize)> = Vec::new();
    for needle in needles {
        let mut from = 0;
        while let Some(p) = find_ci(window, needle, from) {
            highlights.push((p + lead, p + lead + needle.len()));
            from = p + needle.len();
        }
    }
    highlights.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in highlights {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    Snippet { text, highlights: merged }
}

/// 批量清理的筛选条件(方案 12.4)；OpenCode 与回收区中的会话始终排除。
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CleanupFilter {
    /// 两级删除：默认(false)只选原始会话仍存在的会话，删除 agent 中的原始数据、本工具保留文字记录；
    /// 为 true 时只选原始会话已不存在的会话，删除的是本工具中保留的记录。
    pub missing_only: bool,
    pub agents: Vec<Agent>,
    pub empty_only: bool,
    pub subagents_only: bool,
    /// 只选更新时间早于该毫秒时间的会话。
    pub before: Option<i64>,
    pub cwd: Option<String>,
    /// 关键词，规则同会话搜索(标题、别名、对话内容)；为空时不筛选。
    pub q: Option<String>,
}

/// 批量清理预览最多返回的条数。
pub const CLEANUP_LIMIT: u32 = 1000;

impl Index {
    /// 按清理条件列出候选会话，返回 (总数, 最多 `CLEANUP_LIMIT` 条结果)。
    pub fn cleanup_candidates(&self, filter: &CleanupFilter) -> Result<(u64, Vec<super::IndexedSession>)> {
        let status = if filter.missing_only { super::STATUS_MISSING } else { super::STATUS_ACTIVE };
        // 不支持在本工具中删除的 agent 不参与批量清理；标识来自登记表，是固定的字母，可以直接写进 SQL。
        let undeletable: Vec<String> =
            crate::agents::AGENTS.iter().filter(|s| !s.deletable).map(|s| format!("'{}'", s.id)).collect();
        let mut conds = vec![format!("s.status = '{status}'")];
        if !undeletable.is_empty() {
            conds.push(format!("s.agent NOT IN ({})", undeletable.join(", ")));
        }
        let mut params: Vec<Value> = Vec::new();
        if !filter.agents.is_empty() {
            conds.push(format!("s.agent IN ({})", placeholders(filter.agents.len())));
            params.extend(filter.agents.iter().map(|a| Value::Text(a.as_str().to_string())));
        }
        if filter.empty_only {
            conds.push("s.user_message_count = 0".to_string());
        }
        if filter.subagents_only {
            conds.push("s.is_subagent = 1".to_string());
        }
        if let Some(before) = filter.before {
            conds.push("s.updated_at < ?".to_string());
            params.push(Value::Integer(before));
        }
        if let Some(cwd) = filter.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            conds.push("s.cwd LIKE ? ESCAPE '\\'".to_string());
            params.push(Value::Text(like_pattern(cwd)));
        }
        if let Some(q) = filter.q.as_deref() {
            keyword_conditions(&parse_terms(q), &mut conds, &mut params);
        }
        let where_sql = conds.join(" AND ");
        let total: i64 = self.conn().query_row(
            &format!("SELECT count(*) FROM sessions s WHERE {where_sql}"),
            rusqlite::params_from_iter(params.iter()),
            |r| r.get(0),
        )?;
        params.push(Value::Integer(i64::from(CLEANUP_LIMIT)));
        let mut stmt = self.conn().prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM sessions s WHERE {where_sql} ORDER BY s.updated_at IS NULL, s.updated_at, s.id LIMIT ?"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), indexed_session_from_row)?;
        Ok((total as u64, rows.collect::<rusqlite::Result<_>>()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::{record, temp_index};
    use crate::index::{SessionRecord, STATUS_TRASHED};
    use crate::model::Role;

    fn q(text: &str) -> SearchQuery {
        SearchQuery { q: text.to_string(), ..SearchQuery::default() }
    }

    fn ids(page: &SearchPage) -> Vec<String> {
        page.items.iter().map(|h| h.meta.native_id.clone()).collect()
    }

    fn seed(index: &mut Index) {
        let mut recs = vec![
            record(Agent::Claude, "c1", "整理会话管理方案", &["帮我设计一个会话管理工具", "好的，先调研"]),
            record(Agent::Codex, "x1", "Rust 搜索", &["implement RUST search in src/main.rs", "done: foo-bar AND baz"]),
            record(Agent::Grok, "g1", "中文混排", &["Rust中文混排测试", "say \"hi\" 100% done_now C:\\tmp"]),
        ];
        recs[0].meta.updated_at = Some(3_000);
        recs[1].meta.updated_at = Some(2_000);
        recs[2].meta.updated_at = Some(1_000);
        index.upsert_sessions(&recs).unwrap();
    }

    #[test]
    fn parse_terms_quotes_and_truncation() {
        assert_eq!(parse_terms("  a  \"b c\" d "), vec!["a", "b c", "d"]);
        assert!(parse_terms("   ").is_empty());
        let long = "字".repeat(300);
        assert_eq!(parse_terms(&long)[0].chars().count(), MAX_QUERY_CHARS);
    }

    #[test]
    fn literal_and_like_escaping() {
        assert_eq!(fts_literal("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(like_pattern("10%_a\\b"), "%10\\%\\_a\\\\b%");
    }

    #[test]
    fn two_char_chinese_uses_like() {
        let (_d, mut index) = temp_index();
        seed(&mut index);
        assert_eq!(ids(&index.search(&q("会话")).unwrap()), vec!["c1"]);
    }

    #[test]
    fn three_char_chinese_uses_fts() {
        let (_d, mut index) = temp_index();
        seed(&mut index);
        assert_eq!(ids(&index.search(&q("先调研")).unwrap()), vec!["c1"]);
    }

    #[test]
    fn ascii_case_insensitive() {
        let (_d, mut index) = temp_index();
        seed(&mut index);
        assert_eq!(ids(&index.search(&q("rust search")).unwrap()), vec!["x1"]);
        assert_eq!(ids(&index.search(&q("rs")).unwrap()), vec!["x1"]);
    }

    #[test]
    fn mixed_cjk_ascii() {
        let (_d, mut index) = temp_index();
        seed(&mut index);
        assert_eq!(ids(&index.search(&q("Rust中文")).unwrap()), vec!["g1"]);
    }

    #[test]
    fn multi_terms_intersect() {
        let (_d, mut index) = temp_index();
        seed(&mut index);
        assert_eq!(ids(&index.search(&q("会话 调研")).unwrap()), vec!["c1"]);
        assert!(index.search(&q("会话 Rust中文")).unwrap().items.is_empty());
    }

    #[test]
    fn code_literals() {
        let (_d, mut index) = temp_index();
        seed(&mut index);
        assert_eq!(ids(&index.search(&q("src/main.rs")).unwrap()), vec!["x1"]);
        assert_eq!(ids(&index.search(&q("AND")).unwrap()), vec!["x1"]);
        assert_eq!(ids(&index.search(&q("foo-bar")).unwrap()), vec!["x1"]);
        assert_eq!(ids(&index.search(&q("say \"hi\"")).unwrap()), vec!["g1"]);
        assert!(index.search(&q("\"")).is_ok());
    }

    #[test]
    fn like_escapes_percent_underscore_backslash() {
        let (_d, mut index) = temp_index();
        seed(&mut index);
        assert_eq!(ids(&index.search(&q("0%")).unwrap()), vec!["g1"]);
        assert_eq!(ids(&index.search(&q("e_")).unwrap()), vec!["g1"]);
        assert_eq!(ids(&index.search(&q(":\\")).unwrap()), vec!["g1"]);
        assert!(index.search(&q("%")).unwrap().items.iter().all(|h| h.meta.native_id == "g1"));
    }

    #[test]
    fn filters_agent_cwd_days_subagent_status() {
        let (_d, mut index) = temp_index();
        let now = now_ms();
        let mut a = record(Agent::Claude, "a", "t", &["共同关键词"]);
        a.meta.updated_at = Some(now);
        a.meta.cwd = Some("/work/alpha".into());
        let mut b = record(Agent::Codex, "b", "t", &["共同关键词"]);
        b.meta.updated_at = Some(now - 40 * 86_400_000);
        let mut sub = record(Agent::Claude, "sub", "t", &["共同关键词"]);
        sub.meta.updated_at = Some(now);
        sub.meta.is_subagent = true;
        let mut tr = record(Agent::Claude, "tr", "t", &["共同关键词"]);
        tr.meta.updated_at = Some(now);
        index.upsert_sessions(&[a, b, sub, tr]).unwrap();
        index.set_status(Agent::Claude, "tr", STATUS_TRASHED).unwrap();

        let base = q("共同关键词");
        assert_eq!(ids(&index.search(&base).unwrap()).len(), 2);
        let only_codex = SearchQuery { agents: vec![Agent::Codex], ..base.clone() };
        assert_eq!(ids(&index.search(&only_codex).unwrap()), vec!["b"]);
        let by_cwd = SearchQuery { cwd: Some("alpha".into()), ..base.clone() };
        assert_eq!(ids(&index.search(&by_cwd).unwrap()), vec!["a"]);
        let recent = SearchQuery { days: Some(30), ..base.clone() };
        assert_eq!(ids(&index.search(&recent).unwrap()), vec!["a"]);
        let with_sub = SearchQuery { include_subagents: true, ..base.clone() };
        assert_eq!(ids(&index.search(&with_sub).unwrap()).len(), 3);
        let trashed = SearchQuery { statuses: vec![STATUS_TRASHED.into()], ..base };
        assert_eq!(ids(&index.search(&trashed).unwrap()), vec!["tr"]);
    }

    #[test]
    fn pagination_total() {
        let (_d, mut index) = temp_index();
        let recs: Vec<SessionRecord> = (0..7)
            .map(|i| {
                let mut r = record(Agent::Claude, &format!("s{i}"), "t", &["分页内容"]);
                r.meta.updated_at = Some(i);
                r
            })
            .collect();
        index.upsert_sessions(&recs).unwrap();
        let page = index.search(&SearchQuery { limit: 3, offset: 3, ..q("分页内容") }).unwrap();
        assert_eq!(page.total, 7);
        assert_eq!(ids(&page), vec!["s3", "s2", "s1"]);
    }

    #[test]
    fn snippet_centered_on_hit() {
        let (_d, mut index) = temp_index();
        let text = format!("{}命中词{}", "前".repeat(100), "后".repeat(100));
        index.upsert_sessions(&[record(Agent::Claude, "a", "标题", &["开头", text.as_str()])]).unwrap();
        let hit = &index.search(&q("命中词")).unwrap().items[0];
        let chars: Vec<char> = hit.snippet.text.chars().collect();
        assert!(hit.snippet.text.starts_with('…') && hit.snippet.text.ends_with('…'));
        assert_eq!(chars.len(), 1 + 60 + 3 + 60 + 1);
        let (s, e) = hit.snippet.highlights[0];
        assert_eq!(chars[s..e].iter().collect::<String>(), "命中词");
    }

    #[test]
    fn snippet_falls_back_to_first_prompt() {
        let (_d, mut index) = temp_index();
        let prompt = "提问".repeat(100);
        index.upsert_sessions(&[record(Agent::Claude, "a", "独特标题词", &[prompt.as_str()])]).unwrap();
        let hit = &index.search(&q("独特标题词")).unwrap().items[0];
        assert_eq!(hit.snippet.text.chars().count(), FALLBACK_CHARS + 1);
        assert!(hit.snippet.highlights.is_empty());
    }

    #[test]
    fn whitespace_query_lists_recent() {
        let (_d, mut index) = temp_index();
        seed(&mut index);
        let page = index.search(&q("   ")).unwrap();
        assert_eq!(ids(&page), vec!["c1", "x1", "g1"]);
        assert_eq!(page.items[0].snippet.text, "帮我设计一个会话管理工具");
        assert_eq!(page.items[0].matched, None);
    }

    const DAY: i64 = 86_400_000;

    /// 把会话的最后更新时间设为 `days` 天前。
    fn aged(mut r: SessionRecord, days: i64) -> SessionRecord {
        r.meta.updated_at = Some(now_ms() - days * DAY);
        r
    }

    fn matched(page: &SearchPage) -> Vec<Option<MatchField>> {
        page.items.iter().map(|h| h.matched).collect()
    }

    #[test]
    fn relevance_title_beats_newer_reply() {
        let (_d, mut index) = temp_index();
        let a = aged(record(Agent::Claude, "a", "清理进程", &["开始", "好的"]), 30);
        let b = aged(record(Agent::Claude, "b", "其他", &["开始", "已经清理完成"]), 0);
        index.upsert_sessions(&[a, b]).unwrap();
        let page = index.search(&q("清理")).unwrap();
        assert_eq!(ids(&page), vec!["a", "b"]);
        assert_eq!(matched(&page), vec![Some(MatchField::Title), Some(MatchField::Assistant)]);
    }

    #[test]
    fn relevance_same_tier_newer_first() {
        let (_d, mut index) = temp_index();
        let old = aged(record(Agent::Claude, "old", "清理一", &["开始"]), 10);
        let new = aged(record(Agent::Claude, "new", "清理二", &["开始"]), 1);
        index.upsert_sessions(&[old, new]).unwrap();
        assert_eq!(ids(&index.search(&q("清理")).unwrap()), vec!["new", "old"]);
    }

    #[test]
    fn recent_user_input_beats_old_first_prompt() {
        let (_d, mut index) = temp_index();
        let c = aged(record(Agent::Claude, "c", "标题丙", &["请清理目录", "好的"]), 60);
        let mut d = aged(record(Agent::Claude, "d", "标题丁", &["开始", "好的", "再清理一次"]), 0);
        d.messages[2].role = Role::User;
        index.upsert_sessions(&[c, d]).unwrap();
        let page = index.search(&q("清理")).unwrap();
        assert_eq!(ids(&page), vec!["d", "c"]);
        assert_eq!(matched(&page), vec![Some(MatchField::User), Some(MatchField::FirstPrompt)]);
    }

    #[test]
    fn title_from_prompt_counts_as_first_prompt() {
        let (_d, mut index) = temp_index();
        let e = aged(record(Agent::Codex, "e", "清理磁盘…", &["清理磁盘空间并整理目录结构"]), 0);
        let f = aged(record(Agent::Codex, "f", "清理工具", &["帮我做个工具"]), 30);
        index.upsert_sessions(&[e, f]).unwrap();
        let page = index.search(&q("清理")).unwrap();
        assert_eq!(ids(&page), vec!["f", "e"]);
        assert_eq!(page.items[1].matched, Some(MatchField::FirstPrompt));
    }

    #[test]
    fn mixed_like_and_fts_terms_add() {
        let (_d, mut index) = temp_index();
        let g = aged(record(Agent::Claude, "g", "清理并先调研", &["开始"]), 10);
        let h = aged(record(Agent::Claude, "h", "清理", &["开始", "我会先调研"]), 0);
        index.upsert_sessions(&[g, h]).unwrap();
        assert_eq!(ids(&index.search(&q("清理 先调研")).unwrap()), vec!["g", "h"]);
    }

    #[test]
    fn system_only_hit_is_other() {
        let (_d, mut index) = temp_index();
        let mut r = record(Agent::Claude, "s", "t", &["开始", "压缩摘要词在这里"]);
        r.messages[1].role = Role::System;
        index.upsert_sessions(&[r]).unwrap();
        assert_eq!(matched(&index.search(&q("压缩摘要词")).unwrap()), vec![Some(MatchField::Other)]);
    }

    #[test]
    fn sort_updated_keeps_time_order() {
        let (_d, mut index) = temp_index();
        let a = aged(record(Agent::Claude, "a", "清理进程", &["开始", "好的"]), 30);
        let b = aged(record(Agent::Claude, "b", "其他", &["开始", "已经清理完成"]), 0);
        index.upsert_sessions(&[a, b]).unwrap();
        let page = index.search(&SearchQuery { sort: SearchSort::Updated, ..q("清理") }).unwrap();
        assert_eq!(ids(&page), vec!["b", "a"]);
        assert_eq!(matched(&page), vec![Some(MatchField::Assistant), Some(MatchField::Title)]);
    }

    #[test]
    fn relevance_pages_cover_all_without_overlap() {
        let (_d, mut index) = temp_index();
        let recs: Vec<SessionRecord> = (0..7)
            .map(|i| {
                let title = if i % 2 == 0 { format!("清理{i}") } else { format!("t{i}") };
                aged(record(Agent::Claude, &format!("s{i}"), &title, &["开始", "回复里有清理"]), i)
            })
            .collect();
        index.upsert_sessions(&recs).unwrap();
        let all = ids(&index.search(&q("清理")).unwrap());
        assert_eq!(all.len(), 7);
        let paged: Vec<String> = [0, 3, 6]
            .iter()
            .flat_map(|&offset| ids(&index.search(&SearchQuery { offset, limit: 3, ..q("清理") }).unwrap()))
            .collect();
        assert_eq!(paged, all);
    }

    #[test]
    fn null_updated_at_sorts_last_within_score() {
        let (_d, mut index) = temp_index();
        let mut n = record(Agent::Claude, "n", "清理甲", &["开始"]);
        n.meta.updated_at = None;
        let y = aged(record(Agent::Claude, "y", "清理乙", &["开始"]), 400);
        index.upsert_sessions(&[n, y]).unwrap();
        assert_eq!(ids(&index.search(&q("清理")).unwrap()), vec!["y", "n"]);
    }

    #[test]
    fn alias_only_match_found_for_like_and_fts() {
        let (_d, mut index) = temp_index();
        index.upsert_sessions(&[record(Agent::Claude, "s", "周报", &["开始", "好的"])]).unwrap();
        index.set_alias(Agent::Claude, "s", Some("支付回调排查")).unwrap();
        for query in ["回调", "支付回调"] {
            let page = index.search(&q(query)).unwrap();
            assert_eq!(ids(&page), vec!["s"], "{query}");
            assert_eq!(matched(&page), vec![Some(MatchField::Title)], "{query}");
            assert_eq!(page.items[0].alias.as_deref(), Some("支付回调排查"));
        }
    }

    #[test]
    fn alias_hit_ranks_as_title_even_when_title_from_prompt() {
        let (_d, mut index) = temp_index();
        index.upsert_sessions(&[record(Agent::Codex, "e", "清理磁盘…", &["清理磁盘空间并整理目录结构"])]).unwrap();
        index.set_alias(Agent::Codex, "e", Some("清理磁盘")).unwrap();
        assert_eq!(matched(&index.search(&q("清理")).unwrap()), vec![Some(MatchField::Title)]);
    }

    #[test]
    fn whitespace_query_returns_alias() {
        let (_d, mut index) = temp_index();
        seed(&mut index);
        index.set_alias(Agent::Codex, "x1", Some("起个名")).unwrap();
        let page = index.search(&q("")).unwrap();
        assert_eq!(page.items[1].alias.as_deref(), Some("起个名"));
    }

    #[test]
    fn snippet_prefers_user_input() {
        let (_d, mut index) = temp_index();
        let mut r = record(Agent::Claude, "s", "t", &["开头", "AI 提到关键词", "我说关键词"]);
        r.messages[2].role = Role::User;
        index.upsert_sessions(&[r]).unwrap();
        let hit = &index.search(&q("关键词")).unwrap().items[0];
        assert!(hit.snippet.text.contains("我说关键词"), "{}", hit.snippet.text);
    }

    #[test]
    fn cleanup_candidates_filters_and_excludes_opencode() {
        let (_d, mut index) = temp_index();
        let mut empty = record(Agent::Claude, "empty", "t", &["x"]);
        empty.meta.user_message_count = 0;
        empty.meta.updated_at = Some(100);
        let mut sub = record(Agent::Codex, "sub", "t", &["x"]);
        sub.meta.is_subagent = true;
        sub.meta.updated_at = Some(5_000);
        let mut oc = record(Agent::OpenCode, "oc", "t", &["x"]);
        oc.meta.user_message_count = 0;
        let mut trashed = record(Agent::Claude, "tr", "t", &["x"]);
        trashed.meta.user_message_count = 0;
        index.upsert_sessions(&[empty, sub, oc, trashed]).unwrap();
        index.set_status(Agent::Claude, "tr", STATUS_TRASHED).unwrap();

        let ids = |f: CleanupFilter| -> Vec<String> {
            index.cleanup_candidates(&f).unwrap().1.into_iter().map(|s| s.meta.native_id).collect()
        };
        assert_eq!(ids(CleanupFilter { empty_only: true, ..Default::default() }), vec!["empty"]);
        assert_eq!(ids(CleanupFilter { subagents_only: true, ..Default::default() }), vec!["sub"]);
        assert_eq!(ids(CleanupFilter { before: Some(1_000), ..Default::default() }), vec!["empty"]);
        assert_eq!(ids(CleanupFilter { agents: vec![Agent::Codex], ..Default::default() }), vec!["sub"]);
        assert_eq!(ids(CleanupFilter { cwd: Some("demo".into()), ..Default::default() }).len(), 2);
        assert_eq!(index.cleanup_candidates(&CleanupFilter::default()).unwrap().0, 2);
    }

    #[test]
    fn cleanup_levels_split_active_and_missing() {
        let (_d, mut index) = temp_index();
        index.upsert_sessions(&[record(Agent::Claude, "a", "t", &["x"]), record(Agent::Claude, "m", "t", &["x"])]).unwrap();
        index.set_status(Agent::Claude, "m", crate::index::STATUS_MISSING).unwrap();
        let ids = |f: CleanupFilter| -> Vec<String> {
            index.cleanup_candidates(&f).unwrap().1.into_iter().map(|s| s.meta.native_id).collect()
        };
        // 第一级(默认)只清理原始会话仍存在的；第二级只清理原始会话已不存在、只在本工具中保留的记录。
        assert_eq!(ids(CleanupFilter::default()), vec!["a"]);
        assert_eq!(ids(CleanupFilter { missing_only: true, ..Default::default() }), vec!["m"]);
    }

    #[test]
    fn overlong_query_truncated() {
        let (_d, mut index) = temp_index();
        seed(&mut index);
        let long = "a".repeat(10_000);
        assert!(index.search(&q(&long)).unwrap().items.is_empty());
    }

    #[test]
    fn search_hits_carry_fingerprint() {
        let (_dir, mut index) = temp_index();
        seed(&mut index);
        let page = index.search(&SearchQuery::default()).unwrap();
        assert_eq!(page.items[0].fingerprint, "fp-c1");
        assert_eq!(index.search(&q("会话管理")).unwrap().items[0].fingerprint, "fp-c1");
    }

    #[test]
    fn matching_caps_at_limit_and_reports_total() {
        let (_dir, mut index) = temp_index();
        let recs: Vec<SessionRecord> = (0..=MATCHING_LIMIT)
            .map(|i| {
                let mut r = record(Agent::Claude, &format!("s{i}"), "批量", &["提问"]);
                r.meta.updated_at = Some(1_000 + i64::from(i));
                r
            })
            .collect();
        index.upsert_sessions(&recs).unwrap();
        let (total, items) = index.matching(&SearchQuery::default()).unwrap();
        assert_eq!(total, u64::from(MATCHING_LIMIT) + 1);
        assert_eq!(items.len(), MATCHING_LIMIT as usize);
        assert!(items[0].meta.updated_at > items[1].meta.updated_at, "按最后更新倒序");
    }

    #[test]
    fn matching_uses_same_conditions_as_search() {
        let (_dir, mut index) = temp_index();
        seed(&mut index);
        let query = q("rust");
        let (total, items) = index.matching(&query).unwrap();
        assert_eq!(total, index.search(&query).unwrap().total);
        assert_eq!(total, 2);
        assert_eq!(items.iter().map(|s| s.meta.native_id.as_str()).collect::<Vec<_>>(), ["x1", "g1"]);
    }

    #[test]
    fn cleanup_candidates_filter_by_keyword() {
        let (_dir, mut index) = temp_index();
        seed(&mut index);
        let rust = CleanupFilter { q: Some("rust".into()), ..CleanupFilter::default() };
        let (total, items) = index.cleanup_candidates(&rust).unwrap();
        assert_eq!(total, 2);
        assert_eq!(items.iter().map(|s| s.meta.native_id.as_str()).collect::<Vec<_>>(), ["g1", "x1"], "按最后更新从早到晚");
        let none = CleanupFilter { q: Some("不存在的词".into()), ..CleanupFilter::default() };
        assert_eq!(index.cleanup_candidates(&none).unwrap().0, 0);
        let blank = CleanupFilter { q: Some("  ".into()), ..CleanupFilter::default() };
        assert_eq!(index.cleanup_candidates(&blank).unwrap().0, 3, "空关键词不筛选");
    }
}
