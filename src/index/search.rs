//! 搜索(方案第 9 节)：三字及以上的词走 FTS5 trigram，短词回退 LIKE，各词取交集。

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
/// 摘要中命中位置前后各保留的字符数。
const SNIPPET_RADIUS: usize = 60;
/// 回退到首条提问时保留的字符数。
const FALLBACK_CHARS: usize = 120;

/// 搜索条件。
#[derive(Debug, Clone, PartialEq)]
pub struct SearchQuery {
    pub q: String,
    pub agents: Vec<Agent>,
    pub cwd: Option<String>,
    pub days: Option<u32>,
    pub include_subagents: bool,
    pub statuses: Vec<String>,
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

impl Index {
    /// 按条件搜索会话，按更新时间倒序分页返回。
    pub fn search(&self, query: &SearchQuery) -> Result<SearchPage> {
        let terms = parse_terms(&query.q);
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
        for term in &terms {
            if uses_fts(term) {
                conds.push(
                    "(s.id IN (SELECT rowid FROM sessions_fts WHERE sessions_fts MATCH ?) \
                     OR s.id IN (SELECT m.session_id FROM messages m WHERE m.id IN \
                        (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?)))"
                        .to_string(),
                );
                let lit = fts_literal(term);
                params.push(Value::Text(lit.clone()));
                params.push(Value::Text(lit));
            } else {
                conds.push(
                    "(s.title LIKE ? ESCAPE '\\' OR s.first_prompt LIKE ? ESCAPE '\\' \
                     OR EXISTS (SELECT 1 FROM messages m WHERE m.session_id = s.id AND m.text LIKE ? ESCAPE '\\'))"
                        .to_string(),
                );
                let pat = like_pattern(term);
                params.extend(std::iter::repeat_n(Value::Text(pat), 3));
            }
        }
        let where_sql = if conds.is_empty() { "1 = 1".to_string() } else { conds.join(" AND ") };
        let conn = self.conn();

        let total: i64 = conn.query_row(
            &format!("SELECT count(*) FROM sessions s WHERE {where_sql}"),
            rusqlite::params_from_iter(params.iter()),
            |r| r.get(0),
        )?;

        let limit = query.limit.clamp(1, MAX_LIMIT);
        let mut page_params = params.clone();
        page_params.push(Value::Integer(i64::from(limit)));
        page_params.push(Value::Integer(i64::from(query.offset)));
        let sql = format!(
            "SELECT {SESSION_COLUMNS}, s.id FROM sessions s WHERE {where_sql}
             ORDER BY s.updated_at IS NULL, s.updated_at DESC, s.id DESC LIMIT ? OFFSET ?"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(page_params.iter()), |r| {
            Ok((indexed_session_from_row(r)?, r.get::<_, i64>(19)?))
        })?;
        let mut items = Vec::new();
        for row in rows {
            let (session, row_id) = row?;
            let snippet = self.snippet_for(row_id, &terms, &session.meta.first_prompt)?;
            items.push(SearchHit { meta: session.meta, status: session.status, snippet });
        }
        Ok(SearchPage { total: total as u64, items })
    }

    /// 取第一条命中的正文生成摘要；正文都不命中时回退到首条提问。
    fn snippet_for(&self, session_row_id: i64, terms: &[String], first_prompt: &str) -> Result<Snippet> {
        let needles: Vec<Vec<char>> = terms.iter().map(|t| t.chars().collect()).collect();
        if !terms.is_empty() {
            let cond = vec!["text LIKE ? ESCAPE '\\'"; terms.len()].join(" OR ");
            let sql = format!("SELECT text FROM messages WHERE session_id = ? AND ({cond}) ORDER BY seq LIMIT 1");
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
}

/// 批量清理预览最多返回的条数。
pub const CLEANUP_LIMIT: u32 = 1000;

impl Index {
    /// 按清理条件列出候选会话，返回 (总数, 最多 `CLEANUP_LIMIT` 条结果)。
    pub fn cleanup_candidates(&self, filter: &CleanupFilter) -> Result<(u64, Vec<super::IndexedSession>)> {
        let status = if filter.missing_only { super::STATUS_MISSING } else { super::STATUS_ACTIVE };
        let mut conds = vec![format!("s.status = '{status}'"), format!("s.agent != '{}'", Agent::OpenCode.as_str())];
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
}
