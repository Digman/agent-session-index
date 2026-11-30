// Agent 会话索引(Agent Session Index)前端：原生 ES Module，无构建步骤。
// 所有来自会话数据的文本都通过 textContent 写入页面，不拼接 innerHTML。
// 界面文字用 t('中文原文') 取当前语言的版本，英文在 i18n.js 中。

import { LANG, t } from './i18n.js';

const TOKEN = document.querySelector('meta[name="agent-session-index-token"]').content;
// agent 名单来自服务端登记表(GET /api/agents)，读到后才渲染页面；新增 agent 时网页不用改。
const AGENT_SPECS = Object.fromEntries((await (await fetch('/api/agents')).json()).map((a) => [a.id, a]));
const AGENTS = Object.fromEntries(Object.values(AGENT_SPECS).map((a) => [a.id, a.name]));
const TERMINALS = { terminal: 'Terminal', iterm2: 'iTerm2', ghostty: 'Ghostty', cmux: 'cmux' };
const ONE_SHOT_HINT = t('命令只能使用一次，再次使用请重新复制');
const RECENT_MS = 5 * 60 * 1000;
const MESSAGES_PAGE = 200;
const DETAIL_HINT = t('选择左侧的会话查看详情。按 / 键回到搜索框，用 ↑ ↓ 键切换会话。');

// ---- 基础工具 ----

/** 创建元素：attrs 中 on* 为事件，class/text 为快捷属性，其余为属性；children 中的字符串作为文本节点。 */
function h(tag, attrs = {}, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === undefined || v === null || v === false) continue;
    if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'class') el.className = v;
    else if (k === 'text') el.textContent = v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children.flat()) {
    if (c === null || c === undefined || c === false) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return el;
}

/** 调用接口；非 GET 请求带令牌。失败时抛出带中文说明的错误，status 为 HTTP 状态码。 */
async function api(path, { method = 'GET', body } = {}) {
  const opts = { method, headers: {} };
  if (method !== 'GET') opts.headers['X-Agent-Session-Index-Token'] = TOKEN;
  if (body !== undefined) {
    opts.headers['Content-Type'] = 'application/json';
    opts.body = JSON.stringify(body);
  }
  const resp = await fetch(path, opts);
  const data = await resp.json().catch(() => ({}));
  if (!resp.ok) {
    const message = resp.status === 403 && method !== 'GET' ? t('服务已重启或页面已过期，请刷新页面后重试') : data.error || t('请求失败({status})', { status: resp.status });
    const err = new Error(message);
    err.status = resp.status;
    throw err;
  }
  return data;
}

const WEEKDAYS = ['日', '一', '二', '三', '四', '五', '六']; // i18n: 仅中文
const WEEKDAYS_EN = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const MONTHS_EN = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const pad = (n) => String(n).padStart(2, '0');

/** 毫秒时间格式化：中文为“2026年11月27日(周五) 15:15”，英文为“Fri, Nov 27, 2026 15:15”(与后端导出一致)。 */
function fmtTime(ms) {
  if (!ms) return '-';
  const d = new Date(ms);
  const hm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  if (LANG === 'en') return `${WEEKDAYS_EN[d.getDay()]}, ${MONTHS_EN[d.getMonth()]} ${d.getDate()}, ${d.getFullYear()} ${hm}`;
  return `${d.getFullYear()}年${pad(d.getMonth() + 1)}月${pad(d.getDate())}日(周${WEEKDAYS[d.getDay()]}) ${hm}`; // i18n: 仅中文
}

/** 日期刻度用的短日期：中文为“11月27日”，英文为“Nov 27”。不含年份，年份由调用方按需显示。 */
function fmtDay(d) {
  return LANG === 'en' ? `${MONTHS_EN[d.getMonth()]} ${d.getDate()}` : `${pad(d.getMonth() + 1)}月${pad(d.getDate())}日`; // i18n: 仅中文
}

/** 超过 n 个字符时截断并加“…”；按字符截断，不会切开表情等双码元字符。 */
function clip(text, n) {
  const chars = Array.from(text);
  return chars.length > n ? `${chars.slice(0, n).join('')}…` : text;
}

/** 长路径只留最后两段，例如 …/project/my-app；完整路径放在悬停提示里。 */
function shortPath(path) {
  const parts = path.split('/').filter(Boolean);
  return parts.length > 2 ? `…/${parts.slice(-2).join('/')}` : path;
}

const escapeRe = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

/**
 * agent 图标。旁边总有名称文字，所以图标本身不读出(alt 为空)。
 * Codex 有浅色、深色两个版本，都放进页面，由样式按当前外观只显示一个；Grok、OpenCode 是黑色图形，深色下由样式反色。
 */
function agentIcon(agent) {
  const img = (file, cls) => h('img', { class: `agent-icon ${cls}`, src: `/assets/icons/${file}.svg`, alt: '', width: 16, height: 16, decoding: 'async' });
  const spec = AGENT_SPECS[agent];
  if (!spec) return img(agent, agent);
  return spec.icon_dark ? [img(spec.icon, `${agent} icon-light`), img(spec.icon_dark, `${agent} icon-dark`)] : img(spec.icon, agent);
}

let toastTimer;
/**
 * 右下角提示；error 为 true 时用醒目颜色，停留更久。
 * action 为 { label, run } 时附一个按钮(例如“撤销”)，点击后提示随即收起。
 */
function toast(message, error = false, action = null) {
  const el = document.getElementById('toast');
  const hide = () => {
    el.classList.remove('show');
    toastTimer = setTimeout(() => (el.hidden = true), 200);
  };
  // replaceChildren 会把 null 当成文字“null”，没有按钮时只放正文。
  el.replaceChildren(h('span', { text: message }));
  if (action) el.append(h('button', { class: 'toast-action', onclick: () => { clearTimeout(toastTimer); hide(); action.run(); } }, action.label));
  el.className = error ? 'toast error' : 'toast';
  el.hidden = false;
  void el.offsetWidth; // 先按隐藏状态排版一次，进场过渡才会生效
  el.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(hide, error || action ? 8000 : 4000);
}

/** 确认对话框，返回是否确认。lines 中的 { text, warn } 显示为醒目提示。 */
function confirmDialog(title, lines, okText, danger = false) {
  return new Promise((resolve) => {
    const dlg = h('dialog', {},
      h('h2', { text: title }),
      ...lines.map((l) => h('p', { class: l.warn ? 'notice' : '', text: l.text ?? l })),
      h('div', { class: 'dialog-actions' },
        h('button', { class: 'btn', value: 'cancel', onclick: () => dlg.close('cancel') }, t('取消')),
        h('button', { class: danger ? 'btn primary danger' : 'btn primary', onclick: () => dlg.close('ok') }, okText),
      ),
    );
    dlg.addEventListener('close', () => {
      resolve(dlg.returnValue === 'ok');
      dlg.remove();
    });
    document.body.append(dlg);
    dlg.showModal();
  });
}

async function copyText(text) {
  await navigator.clipboard.writeText(text);
}

/** 复制会话 ID，方便在终端执行 `codex resume <ID>` 或在 agent 中输入 `/resume <ID>`。 */
function copySessionId(id) {
  copyText(id).then(() => toast(t('已复制会话 ID')), () => toast(t('复制失败，请手动选择文字复制'), true));
}

/** 只有图标的小按钮；label 同时作为读屏名称和悬停提示。 */
function iconButton(label, icon, onclick) {
  return h('button', { class: `icon-btn i-${icon}`, type: 'button', 'aria-label': label, title: label, onclick });
}

// ---- 外壳：导航与同步状态 ----

const PAGES = [
  ['sessions', t('会话')],
  ['sources', t('数据源')],
  ['cleanup', t('清理')],
  ['trash', t('回收区')],
  ['api', t('接口')],
  ['settings', t('设置')],
];

function shell() {
  const app = document.getElementById('app');
  app.replaceChildren(
    h('header', { class: 'topbar' },
      h('div', { class: 'brand', text: t('Agent 会话索引') }),
      h('nav', { class: 'nav', 'aria-label': t('页面') }, ...PAGES.map(([id, name]) => h('a', { href: `#/${id}`, 'data-page': id }, name))),
      h('div', { class: 'sync', id: 'sync', role: 'status' }, h('span', { class: 'dot' }), h('span', { id: 'sync-text', text: '' })),
    ),
    h('main', { id: 'main' }),
    h('div', { id: 'toast', class: 'toast', role: 'status', 'aria-live': 'polite', hidden: true }),
  );
}

let syncTimer;
async function refreshSync() {
  clearTimeout(syncTimer);
  try {
    const s = await api('/api/sync/status');
    const box = document.getElementById('sync');
    const text = document.getElementById('sync-text');
    box.classList.toggle('running', s.running);
    if (s.running) {
      const agent = AGENTS[s.current] ?? '';
      text.textContent = s.total ? t('正在同步 {agent} {done}/{total}', { agent, done: s.done, total: s.total }) : t('正在同步 {agent}', { agent });
    } else {
      const errs = Object.values(s.last || {}).filter((r) => r.errors.length).length;
      text.textContent = errs ? t('同步完成，{n} 个数据源有错误', { n: errs }) : t('已同步');
    }
    syncTimer = setTimeout(refreshSync, s.running ? 1000 : 10000);
  } catch {
    syncTimer = setTimeout(refreshSync, 10000);
  }
}

function requestSync(agent) {
  return api('/api/sync', { method: 'POST', body: agent ? { agent } : {} }).then(refreshSync).catch(() => {});
}

// 定时同步开启时，页面切回前台也同步一次；关闭定时同步后不再自动同步。启动时和设置页修改后更新。
let autoSync = true;
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'visible' && autoSync) requestSync();
});

// ---- 外观 ----

/** 按设置切换浅色或深色；跟随系统时取系统当前的设置，之后系统切换由 index.html 头部脚本跟进。 */
function applyTheme(setting) {
  const root = document.documentElement;
  root.dataset.themeSetting = setting;
  root.dataset.theme = setting === 'light' || setting === 'dark' ? setting : (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light');
}

// ---- 路由 ----

/** 解析地址“#/页面?参数”。 */
function parseHash() {
  const m = location.hash.match(/^#\/(\w+)(?:\?(.*))?/);
  return { page: m?.[1] || 'sessions', params: new URLSearchParams(m?.[2] || '') };
}

async function route() {
  const { page, params } = parseHash();
  const pages = { sessions: sessionsPage, sources: sourcesPage, cleanup: cleanupPage, trash: trashPage, settings: settingsPage, api: apiPage };
  const current = page in pages ? page : 'sessions';
  document.querySelectorAll('.nav a').forEach((a) => {
    if (a.dataset.page === current) a.setAttribute('aria-current', 'page');
    else a.removeAttribute('aria-current');
  });
  const main = document.getElementById('main');
  // 会话页占满视口高度，列表和详情各自滚动；其他页面随窗口滚动。
  main.classList.toggle('fill', current === 'sessions');
  try {
    await pages[current](main, params);
  } catch (e) {
    main.replaceChildren(h('div', { class: 'empty', text: e.message }));
  }
}

window.addEventListener('hashchange', route);

// ---- 会话页 ----

// seq 为最近一次搜索请求的序号，晚到的旧响应据此丢弃。
// loadingFirst 为新查询首屏尚未返回，此时不允许按旧列表分页。
// sort 为空表示按相关度(接口默认)，'updated' 表示按最后更新；只在有关键词时起作用。
const search = { q: '', agents: new Set(), cwd: '', days: '', subagents: false, sort: '', items: [], total: 0, selected: null, seq: 0, loadingFirst: false };
let detailSeq = 0;
// 当前会话页的筛选控件与各 agent 会话数，清除筛选时据此同步界面。
let filterUI = null;
let openTimer;

const key = (m) => `${m.agent}/${m.native_id}`;
const searchTerms = () => search.q.trim().split(/\s+/).filter(Boolean);
// 缩小结果范围的筛选；“包含子代理会话”只会扩大范围，不算在内。
const hasFilters = () => search.agents.size > 0 || search.cwd !== '' || search.days !== '';

/** 地址带参数时(刷新、收藏或在新标签页打开)以地址为准，否则沿用页面中已有的搜索状态。 */
function applyParams(params) {
  if (![...params.keys()].length) return;
  search.q = params.get('q') || '';
  search.agents = new Set((params.get('agents') || '').split(',').filter((a) => a in AGENTS));
  search.cwd = params.get('cwd') || '';
  search.days = ['7', '30', '90'].includes(params.get('days')) ? params.get('days') : '';
  search.subagents = params.get('sub') === '1';
  search.sort = params.get('sort') === 'updated' ? 'updated' : '';
  search.selected = params.get('s') || null;
}

/** 把搜索条件和选中的会话写进地址。用 replaceState，不产生历史记录，也不触发重新渲染。 */
function syncHash() {
  const p = new URLSearchParams();
  if (search.q) p.set('q', search.q);
  if (search.agents.size) p.set('agents', [...search.agents].join(','));
  if (search.cwd) p.set('cwd', search.cwd);
  if (search.days) p.set('days', search.days);
  if (search.subagents) p.set('sub', '1');
  if (search.sort) p.set('sort', search.sort);
  if (search.selected) p.set('s', search.selected);
  const qs = p.toString();
  history.replaceState(null, '', `#/sessions${qs ? `?${qs}` : ''}`);
}

/** 让筛选控件的按下、禁用状态和“清除筛选”按钮与 search 一致。 */
function syncFilterUI() {
  if (!filterUI) return;
  for (const [id, chip] of filterUI.chips) {
    chip.setAttribute('aria-pressed', String(search.agents.has(id)));
    chip.disabled = !filterUI.counts[id] && !search.agents.has(id);
  }
  filterUI.cwd.value = search.cwd;
  filterUI.days.value = search.days;
  filterUI.clear.hidden = !hasFilters();
}

function clearFilters() {
  search.agents.clear();
  search.cwd = '';
  search.days = '';
  runSearch(true);
}

async function sessionsPage(main, params) {
  const sources = await api('/api/sources');
  if (!sources.some((s) => s.imported)) {
    location.hash = '#/sources';
    return;
  }
  applyParams(params);
  const counts = Object.fromEntries(sources.map((s) => [s.agent, s.imported ? s.session_count : 0]));
  const input = h('input', {
    type: 'search', id: 'q', placeholder: t('搜索标题或对话内容，多个关键词用空格分隔'), value: search.q, autocomplete: 'off',
    'aria-label': t('搜索会话'),
  });
  let debounce;
  input.addEventListener('input', () => {
    clearTimeout(debounce);
    debounce = setTimeout(() => { search.q = input.value; runSearch(true); }, 250);
  });
  input.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowDown') { e.preventDefault(); moveSelection(1); }
    if (e.key === 'Enter') { e.preventDefault(); search.q = input.value; runSearch(true); }
    if (e.key === 'Escape' && input.value) { e.preventDefault(); input.value = ''; search.q = ''; runSearch(true); }
  });

  const chips = new Map(Object.entries(AGENTS).map(([id, name]) => {
    const chip = h('button', { class: 'chip', title: counts[id] ? null : t('还没有导入或没有会话') },
      agentIcon(id), name, h('span', { class: 'count', text: counts[id] }));
    chip.addEventListener('click', () => {
      search.agents.has(id) ? search.agents.delete(id) : search.agents.add(id);
      runSearch(true);
    });
    return [id, chip];
  }));
  const cwd = h('input', { type: 'text', placeholder: t('工作目录包含'), 'aria-label': t('按工作目录筛选') });
  cwd.addEventListener('change', () => { search.cwd = cwd.value; runSearch(true); });
  const days = h('select', { 'aria-label': t('更新时间') },
    ...[['', t('全部时间')], ['7', t('最近 7 天')], ['30', t('最近 30 天')], ['90', t('最近 90 天')]].map(([v, label]) => h('option', { value: v }, label)));
  days.addEventListener('change', () => { search.days = days.value; runSearch(true); });
  const sub = h('input', { type: 'checkbox', checked: search.subagents });
  sub.addEventListener('change', () => { search.subagents = sub.checked; runSearch(true); });
  const clear = h('button', { class: 'link-btn', type: 'button', onclick: clearFilters }, t('清除筛选'));
  // 排序只影响有关键词时的结果顺序，不算筛选；没有关键词时由 renderResults 隐藏。
  const sort = h('select', { class: 'results-sort', id: 'results-sort', 'aria-label': t('排序方式') },
    h('option', { value: '' }, t('按相关度')), h('option', { value: 'updated' }, t('按最后更新')));
  sort.value = search.sort;
  sort.addEventListener('change', () => { search.sort = sort.value; runSearch(true); });
  filterUI = { chips, counts, cwd, days, clear };
  syncFilterUI();

  main.replaceChildren(
    h('section', { class: 'searchbar' },
      h('div', { class: 'search-field' }, input, h('kbd', { class: 'search-kbd', title: t('按 / 键回到搜索框'), 'aria-hidden': 'true' }, '/')),
      h('div', { class: 'filters' },
        h('div', { class: 'chips', role: 'group', 'aria-label': t('按 agent 筛选') }, ...chips.values()),
        cwd, days, h('label', {}, sub, t('包含子代理会话')), clear)),
    h('div', { class: 'split', id: 'split' },
      h('section', { class: 'pane list-pane' },
        h('div', { class: 'results-head' }, h('span', { id: 'results-count' }), sort),
        h('ul', { class: 'results', id: 'results', role: 'listbox', 'aria-label': t('搜索结果') }),
      ),
      h('section', { class: 'pane detail-pane', id: 'detail', 'aria-label': t('会话详情') },
        h('div', { class: 'empty', text: DETAIL_HINT })),
    ),
  );
  await runSearch(true);
  input.focus();
  const sel = search.selected;
  const slash = sel ? sel.indexOf('/') : -1;
  if (slash > 0 && sel.slice(0, slash) in AGENTS) openDetail(sel.slice(0, slash), sel.slice(slash + 1));
  else if (sel) clearDetail();
}

document.addEventListener('keydown', (e) => {
  const q = document.getElementById('q');
  if (e.key === '/' && q && document.activeElement !== q && !['INPUT', 'TEXTAREA', 'SELECT'].includes(document.activeElement?.tagName)) {
    e.preventDefault();
    q.focus();
    q.select();
  }
});

/** 搜索并刷新结果列表；reset 为 true 时从第一页重新取。keepDetail 为 true 时，没有结果也不清掉右侧正在看的会话。 */
async function runSearch(reset, keepDetail = false) {
  if (!reset && search.loadingFirst) return;
  const seq = ++search.seq;
  const offset = reset ? 0 : search.items.length;
  if (reset) {
    // 立即清空旧列表，旧列表上的“加载更多”随之消失。
    search.loadingFirst = true;
    search.items = [];
    search.total = 0;
    syncFilterUI();
    syncHash();
    renderResults();
  }
  const params = new URLSearchParams({ q: search.q, offset: String(offset), limit: '50' });
  if (search.agents.size) params.set('agents', [...search.agents].join(','));
  if (search.cwd) params.set('cwd', search.cwd);
  if (search.days) params.set('days', search.days);
  if (search.subagents) params.set('subagents', 'true');
  if (search.sort) params.set('sort', search.sort);
  let page;
  try {
    page = await api(`/api/sessions?${params}`);
  } catch (e) {
    if (seq === search.seq) {
      search.loadingFirst = false;
      toast(e.message, true);
      renderResults();
    }
    return;
  }
  if (seq !== search.seq) return;
  search.loadingFirst = false;
  search.items.push(...page.items);
  search.total = page.total;
  // 没有任何结果时右侧不再保留上一个会话，避免看起来像是它符合当前条件。
  if (reset && !search.total && search.selected && !keepDetail) clearDetail();
  renderResults();
}

/** 搜索结果中最好的命中位置(接口的 match 字段)。 */
const MATCH_LABELS = {
  title: t('命中标题'), first_prompt: t('命中首条提问'), user: t('命中你的输入'), assistant: t('命中 AI 回复'), other: t('命中其他内容'),
};

function snippetNode(snippet) {
  const chars = Array.from(snippet.text);
  const out = h('div', { class: 'snippet' });
  let pos = 0;
  for (const [s, e] of snippet.highlights) {
    out.append(chars.slice(pos, s).join(''), h('mark', { text: chars.slice(s, e).join('') }));
    pos = e;
  }
  out.append(chars.slice(pos).join(''));
  return out;
}

function renderResults() {
  const list = document.getElementById('results');
  const head = document.getElementById('results-count');
  if (!list) return;
  document.getElementById('results-sort').hidden = searchTerms().length === 0;
  // 有搜索词时摘要显示两行命中上下文，否则只显示一行开头，让一屏放下更多会话。
  list.classList.toggle('has-query', searchTerms().length > 0);
  if (search.loadingFirst) {
    head.textContent = t('正在搜索…');
    list.replaceChildren();
    return;
  }
  head.textContent = search.q.trim() ? t('找到 {n} 个会话', { n: search.total }) : t('共 {n} 个会话', { n: search.total });
  // 日期刻度按本地日期分组。按相关度排序时相邻结果的日期不连续，每行都显示日期。
  // 每条结果始终保留完整时间供朗读和悬停查看。
  const everyDay = searchTerms().length > 0 && search.sort !== 'updated';
  const currentYear = new Date().getFullYear();
  let previousDay;
  list.replaceChildren(...search.items.map((it, i) => {
    const m = it.meta;
    const updated = m.updated_at ? new Date(m.updated_at) : null;
    const day = updated?.toDateString();
    const newDay = updated && (everyDay || day !== previousDay);
    previousDay = day;
    const fullTime = fmtTime(m.updated_at);
    const dateLabel = newDay ? fmtDay(updated) : null;
    const yearLabel = newDay && updated.getFullYear() !== currentYear ? (LANG === 'en' ? String(updated.getFullYear()) : `${updated.getFullYear()}年`) : null; // i18n: 仅中文
    const timeLabel = updated ? pad(updated.getHours()) + ':' + pad(updated.getMinutes()) : '-';
    const li = h('li', {
      class: 'result', role: 'option', tabindex: '-1', 'aria-selected': String(search.selected === key(m)), 'data-index': i,
    },
      h('time', { class: 'result-date', datetime: updated?.toISOString(), title: fullTime },
        h('span', { class: 'sr-only', text: fullTime }),
        h('span', { class: 'date-scale', 'aria-hidden': 'true' },
          yearLabel ? h('span', { class: 'date-year', text: yearLabel }) : null,
          dateLabel ? h('span', { class: 'date-day', text: dateLabel }) : null,
          h('span', { class: 'date-hour', text: timeLabel }),
        ),
      ),
      h('div', { class: 'result-copy' },
        h('div', { class: 'title', text: it.alias || m.title || t('未命名会话') }),
        h('div', { class: 'meta' },
          h('span', { class: 'agent' }, agentIcon(m.agent), AGENTS[m.agent]),
          h('span', { text: t('{n} 条记录', { n: m.message_count }) }),
          it.match ? h('span', { class: 'hit-in', text: MATCH_LABELS[it.match] }) : null,
          it.status === 'missing' ? h('span', { class: 'badge warn', text: t('原始会话已不存在') }) : null,
          m.archived ? h('span', { class: 'badge', text: t('已归档') }) : null,
          m.content_level === 'preview' ? h('span', { class: 'badge', text: t('仅预览') }) : null,
          // 只显示前 8 个字符；点击只复制完整 ID，不打开会话。放在路径前，空间不够时由路径省略。
          h('button', {
            class: 'sid', type: 'button', tabindex: '-1', title: t('会话 ID：{id}，点击复制', { id: m.native_id }),
            onclick: (e) => { e.stopPropagation(); copySessionId(m.native_id); },
          }, m.native_id.slice(0, 8)),
          m.cwd ? h('span', { class: 'path', title: m.cwd, text: shortPath(m.cwd) }) : null,
        ),
        snippetNode(it.snippet),
      ),
    );
    li.addEventListener('click', () => openDetail(m.agent, m.native_id));
    li.addEventListener('keydown', (e) => {
      if (e.key === 'ArrowDown') { e.preventDefault(); moveSelection(1); }
      if (e.key === 'ArrowUp') { e.preventDefault(); moveSelection(-1); }
      if (e.key === 'Enter') openDetail(m.agent, m.native_id);
    });
    return li;
  }));
  // 列表只有一个 Tab 停靠点：选中的会话，没有选中时是第一条。
  const stop = list.querySelector('[aria-selected="true"]') ?? list.querySelector('.result');
  stop?.setAttribute('tabindex', '0');
  if (search.items.length < search.total) {
    list.append(h('li', {}, h('button', { class: 'more', onclick: () => runSearch(false) },
      t('加载更多(已显示 {shown} 个，共 {total} 个)', { shown: search.items.length, total: search.total }))));
  }
  if (!search.items.length) {
    const filtered = hasFilters();
    const text = search.q.trim()
      ? (filtered ? t('没有符合当前关键词和筛选的会话。') : t('没有匹配的会话，换个关键词试试。'))
      : (filtered ? t('没有符合当前筛选的会话。') : t('还没有会话。到“数据源”页导入或同步。'));
    list.append(h('li', { class: 'empty' }, h('p', { text }), filtered ? h('button', { class: 'btn', onclick: clearFilters }, t('清除筛选')) : null));
  }
}

/** 键盘上下移动选中项；停下 200ms 后自动打开，按住方向键快速移动时不会逐条读取。在第一条按 ↑ 回到搜索框。 */
function moveSelection(delta) {
  const items = [...document.querySelectorAll('.result')];
  if (!items.length) return;
  const cur = items.indexOf(document.activeElement);
  if (cur === 0 && delta < 0) {
    document.getElementById('q')?.focus();
    return;
  }
  const next = items[Math.max(0, Math.min(items.length - 1, cur + delta))];
  items.forEach((el) => el.setAttribute('tabindex', el === next ? '0' : '-1'));
  next.focus();
  next.scrollIntoView({ block: 'nearest' });
  clearTimeout(openTimer);
  // 窄屏上详情会盖住列表，只在按 Enter 时打开。
  if (matchMedia('(max-width: 900px)').matches) return;
  const m = search.items[Number(next.dataset.index)].meta;
  openTimer = setTimeout(() => openDetail(m.agent, m.native_id), 200);
}

/** 清空右侧详情，回到提示状态。 */
function clearDetail(text = DETAIL_HINT) {
  ++detailSeq;
  search.selected = null;
  document.getElementById('detail')?.replaceChildren(h('div', { class: 'empty', text }));
  document.getElementById('split')?.classList.remove('showing-detail');
  document.querySelectorAll('.result[aria-selected="true"]').forEach((el) => el.setAttribute('aria-selected', 'false'));
  syncHash();
}

async function openDetail(agent, id) {
  clearTimeout(openTimer);
  const seq = ++detailSeq;
  search.selected = `${agent}/${id}`;
  syncHash();
  const results = [...document.querySelectorAll('.result')];
  const chosen = results.find((el) => {
    const it = search.items[Number(el.dataset.index)];
    return it && key(it.meta) === search.selected;
  });
  results.forEach((el) => {
    el.setAttribute('aria-selected', String(el === chosen));
    if (chosen) el.setAttribute('tabindex', el === chosen ? '0' : '-1');
  });
  const pane = document.getElementById('detail');
  document.getElementById('split')?.classList.add('showing-detail');
  pane.replaceChildren(h('div', { class: 'detail skeleton', 'aria-busy': 'true' },
    h('span', { class: 'sr-only', text: t('正在读取会话…') }),
    h('div', { class: 'sk sk-title' }), h('div', { class: 'sk sk-line' }), h('div', { class: 'sk sk-line' }), h('div', { class: 'sk sk-line short' }),
    h('div', { class: 'sk sk-block' })));
  const terms = searchTerms();
  let d;
  try {
    d = await api(`/api/sessions/${agent}/${encodeURIComponent(id)}`);
  } catch (e) {
    if (seq === detailSeq) pane.replaceChildren(h('div', { class: 'empty', text: e.message }));
    return;
  }
  if (seq !== detailSeq) return;
  renderDetail(pane, d, terms);
}

/** 会话详情：标题与关键信息、操作、可展开的更多信息、对话记录，右侧是对话导航条。 */
function renderDetail(pane, d, terms) {
  const m = d.session;
  const title = m.title || t('未命名会话');
  // wide 的项(说明、ID、首条提问)较长，在多列排布中独占一行。
  const fact = (k, v, { mono = false, wide = false } = {}) =>
    h('div', { class: wide ? 'fact wide' : 'fact' }, h('dt', { text: k }), h('dd', { class: mono ? 'mono' : '', text: v || '-' }));
  const exportLink = (format, label) =>
    h('a', { class: 'btn', href: `/api/sessions/${m.agent}/${encodeURIComponent(m.native_id)}/export?format=${format}`, download: '' }, label);
  const others = Object.keys(AGENTS).filter((a) => a !== m.agent);
  const target = h('select', { class: 'btn', 'aria-label': t('接续目标') }, ...others.map((a) => h('option', { value: a }, AGENTS[a])));
  const canLaunch = d.status === 'active';
  const resume = () => launch(m, false);
  // fork 方式与其他几家不同的 agent(见登记表的 fork_note)，悬停提示里说明差异；
  // 不能从命令行 fork 的 agent 按钮置灰，提示 fork_note 中的替代办法。
  const spec = AGENT_SPECS[m.agent];
  const forkNote = spec?.fork_note;
  const forkHint = !spec?.forkable
    ? forkNote
    : forkNote
      ? t('基于这个会话开一个新会话，原会话不变。{note}', { note: forkNote })
      : t('基于这个会话开一个新会话，原会话不变');

  // 别名只存在本工具中，原始会话已不存在时也能改；按钮文字随有无别名在“起别名”“改别名”之间切换(见 showHead)。
  const aliasBtn = h('button', { class: 'btn', title: t('别名只保存在本工具中，不改动 agent 的会话'), onclick: () => editAlias() });
  const actions = h('div', { class: 'actions' },
    h('button', {
      class: 'btn primary', disabled: !canLaunch, onclick: resume,
      title: spec?.desktop_app ? t('{agent} 没有可用的命令行界面：在 {agent} 中打开会话的工作目录，再从任务列表中选择这个会话', { agent: AGENTS[m.agent] }) : null,
    }, t('恢复会话')),
    h('button', { class: 'btn', disabled: !canLaunch || !spec?.forkable, title: forkHint, onclick: () => launch(m, false, true) }, t('Fork 会话')),
    h('button', { class: 'btn', disabled: !canLaunch, title: ONE_SHOT_HINT, onclick: () => launch(m, true) }, t('复制命令')),
    aliasBtn,
    h('span', { class: 'sep', 'aria-hidden': 'true' }),
    exportLink('md', t('导出 Markdown')),
    exportLink('json', t('导出 JSON')),
    h('span', { class: 'sep', 'aria-hidden': 'true' }),
    target,
    h('button', { class: 'btn', onclick: () => handoff(m, target.value) }, t('交给其他 agent 继续')),
    h('button', {
      class: 'btn danger push', disabled: !d.deletable, title: d.deletable ? null : t('{agent} 会话请在 {agent} 中删除', { agent: AGENTS[m.agent] }),
      onclick: () => trashSession(m, d.fingerprint, d.status === 'missing'),
    }, t('移入回收区')),
  );
  const tr = transcript(d.messages, { textOnly: d.status === 'missing' || Boolean(d.load_error), terms, canLaunch, onResume: resume });

  // 标题区：有别名时显示别名，原标题以次要文字列在下方。点操作区的“起别名”后在标题原位换成输入框，只改标题区，不重绘对话记录。
  const headBox = h('header', { class: 'detail-head' });
  const showHead = () => {
    const name = d.alias || title;
    // replaceChildren 会把 null 当成文字“null”插入，所以先滤掉没有的部分。
    headBox.replaceChildren(...[
      h('h1', { class: 'detail-title', text: name, title: name.length > 60 ? clip(name, 300) : null }),
      d.alias ? h('p', { class: 'detail-original', text: t('原标题：{title}', { title: clip(title, 200) }) }) : null,
      h('div', { class: 'detail-meta' },
        h('span', { class: 'agent' }, agentIcon(m.agent), AGENTS[m.agent]),
        h('span', { text: t('最后更新 {time}', { time: fmtTime(m.updated_at) }) }),
        h('span', { text: t('{n} 条记录', { n: m.message_count }) }),
        m.cwd ? h('span', { class: 'path mono', text: m.cwd }) : null,
        h('span', { class: 'sid-full mono', text: m.native_id }),
        h('button', { class: 'link-btn', type: 'button', onclick: () => copySessionId(m.native_id) }, t('复制会话 ID')),
      ),
    ].filter(Boolean));
    aliasBtn.textContent = d.alias ? t('改别名') : t('起别名');
  };
  const editAlias = () => {
    const input = h('input', {
      type: 'text', class: 'alias-input', value: d.alias || '', maxlength: 80,
      placeholder: t('给这个会话起个好记的名字'), 'aria-label': t('会话别名'),
    });
    const save = async () => {
      try {
        const r = await api(`/api/sessions/${m.agent}/${encodeURIComponent(m.native_id)}/alias`, { method: 'PUT', body: { alias: input.value } });
        toast(r.alias ? t('别名已保存') : t('别名已删除'));
        // 保存期间已切到别的会话或页面时，只提示结果，不再改动当前页面。
        if (!headBox.isConnected) return;
        d.alias = r.alias;
        // 别名参与匹配和排序：有关键词时重新搜索，但保留正在看的会话；没有关键词时列表按时间排序，只更新这一项的标题。
        const listed = search.items.find((it) => key(it.meta) === key(m));
        if (searchTerms().length) {
          runSearch(true, true);
        } else if (listed) {
          listed.alias = r.alias;
          renderResults();
        }
        showHead();
      } catch (e) {
        toast(e.message, true);
      }
    };
    input.addEventListener('keydown', (e) => {
      // 输入法选字时的回车和 Esc 交给输入法，不当作保存或取消。
      if (e.isComposing || e.keyCode === 229) return;
      if (e.key === 'Enter') { e.preventDefault(); save(); }
      if (e.key === 'Escape') { e.preventDefault(); showHead(); }
    });
    headBox.replaceChildren(
      h('div', { class: 'alias-edit' }, input,
        h('button', { class: 'btn primary', type: 'button', onclick: save }, t('保存')),
        h('button', { class: 'btn', type: 'button', onclick: showHead }, t('取消'))),
      h('p', { class: 'hint', text: t('别名只保存在本工具中，不改动 agent 的会话。清空后保存即删除别名。') }),
    );
    input.focus();
    input.select();
  };
  showHead();

  pane.replaceChildren(h('div', { class: 'detail' },
    h('button', { class: 'btn back', onclick: () => document.getElementById('split')?.classList.remove('showing-detail') }, t('返回列表')),
    headBox,
    d.status === 'missing' ? h('p', { class: 'notice', text: t('原始会话已不存在，无法恢复。下方是已索引的对话正文。') }) : null,
    d.load_error ? h('p', { class: 'notice', text: t('{error}。下方是已索引的对话正文。', { error: d.load_error }) }) : null,
    actions,
    d.deletable ? null : h('p', { class: 'hint', text: t('{agent} 会话请在 {agent} 中删除。', { agent: AGENTS[m.agent] }) }),
    h('details', { class: 'more-info' },
      h('summary', { text: t('更多信息') }),
      h('dl', { class: 'facts' },
        fact(t('分支'), m.git_branch),
        fact(t('模型'), m.model),
        fact(t('开始时间'), fmtTime(m.created_at)),
        fact(t('内容完整度'), t('{label}：{note}', { label: d.completeness_label, note: d.completeness_note }), { wide: true }),
        fact(t('会话 ID'), m.native_id, { mono: true, wide: true }),
        m.first_prompt ? fact(t('首条提问'), clip(m.first_prompt, 300), { wide: true }) : null,
      )),
    tr.box,
  ), tr.rail);
  tr.start(actions);
}

/** 在默认终端恢复会话；fork 为 true 时改为基于原会话开一个新会话。dryRun 时只复制一次性命令，不打开终端。 */
async function launch(m, dryRun, fork = false) {
  try {
    const r = await api(`/api/sessions/${m.agent}/${encodeURIComponent(m.native_id)}/launch`, { method: 'POST', body: { dry_run: dryRun, fork } });
    if (dryRun) {
      await copyText(r.command);
      toast(t('命令已复制。{hint}。', { hint: ONE_SHOT_HINT }));
    } else if (r.launched) {
      // 用桌面版打开的 agent(登记表的 desktop_app)只能打开会话的工作目录，需要在它的任务列表中选择会话。
      toast(fork ? t('已在终端中 fork 会话')
        : AGENT_SPECS[m.agent].desktop_app ? t('已在 {agent} 中打开工作目录，请在任务列表中选择这个会话', { agent: AGENTS[m.agent] })
        : t('已在终端中恢复会话'));
    } else {
      await copyText(r.command).catch(() => {});
      toast(t('{error}\n命令已复制，可在终端中粘贴执行。', { error: r.error }), true);
    }
  } catch (e) {
    toast(e.message, true);
  }
}

async function handoff(m, target) {
  // 用桌面版打开的 agent(登记表的 desktop_app)只打开原工作目录，交接提示复制到剪贴板，新建任务后粘贴。
  const desktop = AGENT_SPECS[target].desktop_app;
  const ok = await confirmDialog(t('交给其他 agent 继续'), [
    desktop
      ? t('将把这个会话的对话记录写成交接文件，在 {agent} 中打开原工作目录，并把交接提示复制到剪贴板；在 {agent} 中新建任务后粘贴并发送，它会先读取交接文件再继续。', { agent: AGENTS[target] })
      : t('将把这个会话的对话记录写成交接文件，并在原工作目录启动 {agent}，让它先读取交接文件再继续。', { agent: AGENTS[target] }),
    t('交接文件在工作目录之外，目标 agent 读取时如需授权，请在 agent 中确认。'),
  ], t('启动 {agent}', { agent: AGENTS[target] }));
  if (!ok) return;
  try {
    const r = await api(`/api/sessions/${m.agent}/${encodeURIComponent(m.native_id)}/handoff`, { method: 'POST', body: { target } });
    if (r.launched && desktop) toast(t('已在 {agent} 中打开工作目录，交接提示已复制到剪贴板，新建任务后粘贴并发送。交接文件：{file}', { agent: AGENTS[target], file: r.handoff_file }));
    else if (r.launched) toast(t('已启动 {agent}，交接文件：{file}', { agent: AGENTS[target], file: r.handoff_file }));
    else {
      await copyText(r.command).catch(() => {});
      toast(t('{error}\n命令已复制，可在终端中粘贴执行。', { error: r.error }), true);
    }
  } catch (e) {
    toast(e.message, true);
  }
}

/** 移入回收区。原始会话还在时属于第一级删除，已不存在时属于第二级，确认框分别说明彻底删除后的结果。 */
async function trashSession(m, fingerprint, missing) {
  const title = t('“{title}”', { title: clip(m.title || t('未命名会话'), 80) });
  const lines = missing
    ? [t('{title}的原始会话已不存在，这里只有本工具保留的对话文字。移入回收区后可以还原；在回收区彻底删除后，这些记录也会删除，无法再搜索和查看。', { title })]
    : [t('{title}将移入回收区，可以在回收区还原。在回收区彻底删除后，原始会话从 {agent} 中删除，本工具仍保留对话文字，可以搜索和查看。', { title, agent: AGENTS[m.agent] })];
  if (m.updated_at && Date.now() - m.updated_at < RECENT_MS) lines.push({ text: t('该会话可能仍在运行。'), warn: true });
  if (!(await confirmDialog(t('移入回收区'), lines, t('移入回收区'), true))) return;
  try {
    const r = await api(`/api/sessions/${m.agent}/${encodeURIComponent(m.native_id)}/trash`, { method: 'POST', body: { fingerprint } });
    search.items = search.items.filter((it) => key(it.meta) !== key(m));
    search.total = Math.max(0, search.total - 1);
    renderResults();
    clearDetail(t('会话已移入回收区，可以在“回收区”页还原。'));
    toast(t('已移入回收区'), false, {
      label: t('撤销'),
      run: async () => {
        try {
          await api(`/api/trash/${encodeURIComponent(r.entry)}/restore`, { method: 'POST', body: {} });
          toast(t('已还原，同步完成后会回到列表中'));
          refreshSync();
        } catch (e) {
          toast(e.message, true);
        }
      },
    });
  } catch (e) {
    toast(e.message, true);
  }
}

/**
 * 对话记录的内容筛选。keep(信息, 块) 决定保留哪些块，块全部被筛掉的信息不显示。
 * 按块而不是按角色筛选：Claude Code 的工具结果记在用户角色下，Codex、Grok Build 的工具调用是单独的助手信息。
 * 系统信息只在“全部”中显示。
 */
const TRANSCRIPT_VIEWS = {
  all: { label: t('全部'), empty: t('没有可显示的对话记录。'), keep: () => true },
  user: {
    label: t('用户'), empty: t('没有可显示的用户信息。'),
    keep: (m, b) => m.role === 'user' && b.type === 'text' && b.text.trim() !== '',
  },
  assistant: {
    label: t('助手'), empty: t('没有可显示的助手回复。'),
    keep: (m, b) => m.role === 'assistant' && (b.type === 'text' || b.type === 'thinking'),
  },
  tools: {
    label: t('工具调用'), empty: t('没有可显示的工具调用。'),
    keep: (m, b) => b.type === 'tool_call' || b.type === 'tool_result',
  },
};
// 当前筛选，切换会话时保留。
let transcriptView = 'all';

/**
 * 对话记录：吸顶的工具栏(内容筛选、命中导航、跳到开头或最新、恢复会话)、按段显示的记录，以及右侧导航条。
 * 记录很多时只显示一段(MESSAGES_PAGE 条)，跳转时以目标为中心重新取一段，前后都能继续展开。
 * textOnly 为 true 表示记录来自索引(只有正文，没有工具调用与思考)；terms 为打开会话时的搜索词。
 * 返回 { box, rail, start }：两者插入页面后调用 start(操作区元素)，开始监听滚动并停到第一处命中。
 */
function transcript(messages, { textOnly, terms, canLaunch, onResume }) {
  const views = Object.fromEntries(Object.entries(TRANSCRIPT_VIEWS).map(([id, v]) => [id, messages.flatMap((m) => {
    const blocks = m.blocks.filter((b) => v.keep(m, b));
    return blocks.length ? [{ ...m, blocks }] : [];
  })]));
  // 与后端一致：多个词以空格分隔，正文含任意一个词即算命中，不区分大小写。
  const pattern = terms.map(escapeRe).join('|');
  const markRe = pattern ? new RegExp(pattern, 'giu') : null;
  const hitRe = pattern ? new RegExp(pattern, 'iu') : null;

  const box = h('section', { class: 'transcript', 'aria-label': t('对话记录') });
  const list = h('div', { class: 'msgs' });
  const earlier = h('button', { class: 'more', hidden: true, onclick: () => showEarlier() });
  const later = h('button', { class: 'more', hidden: true, onclick: () => showLater() });

  // 内容筛选：分段控件，选中块滑动到新选项。
  const chips = Object.entries(TRANSCRIPT_VIEWS).map(([id, v]) => h('button', {
    class: 'seg', 'aria-pressed': String(id === transcriptView), onclick: () => show(id),
  }, v.label, h('span', { class: 'count', text: views[id].length })));
  const indicator = h('span', { class: 'seg-indicator', 'aria-hidden': 'true' });
  const segmented = h('div', { class: 'segmented', role: 'group', 'aria-label': t('筛选对话内容') }, indicator, ...chips);
  // 选中块对准当前选项。animate 时先停在旧位置并按旧宽度缩放，再只过渡 transform 到新位置。
  const place = (animate) => {
    const btn = chips[Object.keys(TRANSCRIPT_VIEWS).indexOf(transcriptView)];
    // 按屏幕上的实际位置取起点，连续快速切换时从动画中途接着走。
    const r = indicator.getBoundingClientRect();
    const from = animate && r.width ? { x: r.left - segmented.getBoundingClientRect().left - segmented.clientLeft, w: r.width } : null;
    indicator.style.transition = 'none';
    indicator.style.width = `${btn.offsetWidth}px`;
    indicator.style.transform = from ? `translateX(${from.x}px) scaleX(${from.w / btn.offsetWidth})` : `translateX(${btn.offsetLeft}px)`;
    if (!from) return;
    void indicator.offsetWidth;
    indicator.style.transition = '';
    indicator.style.transform = `translateX(${btn.offsetLeft}px)`;
  };
  // 首次插入页面、字体加载或窗口缩放后重新对准，不带动画。
  new ResizeObserver(() => place(false)).observe(segmented);

  // 命中导航与跳转
  const hitLabel = h('span', { class: 'hit-label', 'aria-live': 'polite' });
  const prevHit = iconButton(t('上一处命中'), 'up', () => stepHit(-1));
  const nextHit = iconButton(t('下一处命中'), 'down', () => stepHit(1));
  const hitnav = h('div', { class: 'hitnav', hidden: !terms.length }, hitLabel, prevHit, nextHit);
  const toStart = iconButton(t('跳到开头'), 'top', () => jumpTo(0, false));
  const toLatest = iconButton(t('跳到最新'), 'bottom', () => jumpTo(items.length - 1, false));
  // 页头的操作区滚出视野后，工具栏里显示一个“恢复会话”，不用滚回顶部。
  const barResume = h('button', { class: 'btn primary small bar-resume', disabled: !canLaunch, onclick: onResume }, t('恢复会话'));
  const bar = h('div', { class: 'transcript-filter' }, segmented, hitnav, h('div', { class: 'bar-end' }, toStart, toLatest, barResume));

  // 导航条：整段对话按位置缩成一条竖线，标出提问、命中和出错的工具结果，点击跳转。只给鼠标用，键盘有上面的按钮。
  const railHere = h('span', { class: 'rail-here' });
  const railTrack = h('div', { class: 'rail-track', title: t('对话导航：蓝色是你的提问，黄色是搜索命中，红色是出错的工具结果。点击跳到对应位置。') });
  const rail = h('div', { class: 'rail', 'aria-hidden': 'true' }, railTrack);

  let items = [];
  let hits = [];
  let hitPos = -1;
  let lo = 0; // 已显示的这一段记录：[lo, hi)
  let hi = 0;

  const scroller = () => box.closest('.detail');
  // 日期只在换天处和这一段的第一条显示，其余只显示时分。往后追加的一段紧接已显示的记录，第一条不重复日期。
  const dayOf = (ts) => (ts ? new Date(ts).toDateString() : null);
  const nodes = (from, to, append = false) => items.slice(from, to).map((msg, k) => {
    const prev = items[from + k - 1];
    const showDay = !prev || (k === 0 && !append) || dayOf(prev.ts) !== dayOf(msg.ts);
    return messageNode(msg, from + k, markRe, showDay);
  });
  const syncMore = () => {
    earlier.hidden = lo === 0;
    earlier.textContent = t('显示前面的记录(还有 {n} 条记录)', { n: lo });
    later.hidden = hi >= items.length;
    later.textContent = t('显示更多(还有 {n} 条记录)', { n: items.length - hi });
  };
  const renderWindow = (from) => {
    lo = Math.max(0, Math.min(from, items.length - MESSAGES_PAGE));
    hi = Math.min(items.length, lo + MESSAGES_PAGE);
    list.replaceChildren(...nodes(lo, hi));
    syncMore();
  };
  const showLater = () => {
    const to = Math.min(items.length, hi + MESSAGES_PAGE);
    list.append(...nodes(hi, to, true));
    hi = to;
    syncMore();
  };
  const showEarlier = () => {
    const sc = scroller();
    const before = sc.scrollHeight;
    const from = Math.max(0, lo - MESSAGES_PAGE);
    list.prepend(...nodes(from, lo));
    lo = from;
    syncMore();
    // 在前面插入记录后保持当前阅读位置不动。
    sc.scrollTop += sc.scrollHeight - before;
  };

  // 当前位置：工具栏下方第一条可见记录，在导航条上用一条横线标出。
  let hereFrame = 0;
  const updateHere = () => {
    cancelAnimationFrame(hereFrame);
    hereFrame = requestAnimationFrame(() => {
      const top = bar.getBoundingClientRect().bottom;
      const first = [...list.children].find((el) => el.getBoundingClientRect().bottom > top);
      const i = first ? Number(first.dataset.i) : 0;
      railHere.style.transform = `translateY(${(items.length > 1 ? i / (items.length - 1) : 0) * railTrack.clientHeight}px)`;
    });
  };

  /** 跳到第 idx 条：不在已显示的那一段时以它为中心重新取一段，滚到工具栏下方；flash 时短暂高亮。 */
  const jumpTo = (idx, flash = true) => {
    if (!items.length) return;
    if (idx < lo || idx >= hi) renderWindow(idx - 20);
    const el = list.querySelector(`[data-i="${idx}"]`);
    const sc = scroller();
    if (sc.scrollHeight > sc.clientHeight) {
      sc.scrollTop += el.getBoundingClientRect().top - sc.getBoundingClientRect().top - bar.offsetHeight - 8;
    } else {
      el.scrollIntoView({ block: 'center' });
    }
    if (flash) {
      el.classList.remove('flash');
      void el.offsetWidth; // 重新触发高亮动画
      el.classList.add('flash');
    }
    updateHere();
  };

  const syncHits = () => {
    if (!terms.length) return;
    hitLabel.textContent = hits.length ? t('命中 {pos}/{total}', { pos: hitPos + 1, total: hits.length }) : t('正文中没有命中');
    prevHit.disabled = nextHit.disabled = hits.length === 0;
  };
  const stepHit = (delta) => {
    if (!hits.length) return;
    hitPos = (hitPos + delta + hits.length) % hits.length;
    jumpTo(hits[hitPos]);
    syncHits();
  };

  const renderRail = () => {
    const n = items.length;
    const seen = new Set();
    const marks = [];
    // 同一类标记落在同一像素附近时只画一个，避免几千条记录画出几千个节点。
    const add = (i, kind, label) => {
      const pos = n > 1 ? i / (n - 1) : 0;
      const slot = `${kind}${Math.round(pos * 300)}`;
      if (seen.has(slot)) return;
      seen.add(slot);
      marks.push(h('span', { class: `rail-mark ${kind}`, style: `top: ${(pos * 100).toFixed(3)}%`, 'data-i': i, title: label }));
    };
    items.forEach((msg, i) => {
      const text = msg.blocks.find((b) => b.type === 'text');
      if (msg.role === 'user' && text) add(i, 'prompt', t('第 {n} 条，你的提问：{text}', { n: i + 1, text: clip(text.text.trim(), 40) }));
      if (msg.blocks.some((b) => b.type === 'tool_result' && b.is_error)) add(i, 'error', t('第 {n} 条，工具结果出错', { n: i + 1 }));
    });
    hits.forEach((i) => add(i, 'hit', t('第 {n} 条，搜索命中', { n: i + 1 })));
    railTrack.replaceChildren(...marks, railHere);
    rail.hidden = n < 2;
  };
  railTrack.addEventListener('click', (e) => {
    const mark = e.target.closest('.rail-mark');
    const r = railTrack.getBoundingClientRect();
    const idx = mark ? Number(mark.dataset.i) : Math.round(((e.clientY - r.top) / r.height) * (items.length - 1));
    jumpTo(Math.max(0, Math.min(items.length - 1, idx)), Boolean(mark));
  });

  const show = (id) => {
    const changed = id !== transcriptView;
    transcriptView = id;
    chips.forEach((c, i) => c.setAttribute('aria-pressed', String(Object.keys(TRANSCRIPT_VIEWS)[i] === id)));
    if (changed) place(true);
    items = views[id];
    hits = hitRe ? items.flatMap((msg, i) => (msg.blocks.some((b) => b.type === 'text' && hitRe.test(b.text)) ? [i] : [])) : [];
    hitPos = -1;
    syncHits();
    renderRail();
    renderWindow(0);
    if (!items.length) {
      const empty = id === 'tools' && textOnly ? t('已索引的正文不含工具调用。') : TRANSCRIPT_VIEWS[id].empty;
      list.replaceChildren(h('p', { class: 'empty', text: empty }));
    }
    // 工具栏已吸顶(已滚过记录开头)时把详情栏滚回记录开头，否则会停在新结果的中间。只滚动详情栏，不带动整个页面。
    const gap = bar.getBoundingClientRect().bottom - list.getBoundingClientRect().top;
    const sc = scroller();
    if (sc && gap > 1) sc.scrollTop -= gap;
    if (sc) updateHere();
  };

  box.append(bar, earlier, list, later);
  show(transcriptView);

  const start = (actionsEl) => {
    const sc = scroller();
    sc.addEventListener('scroll', updateHere, { passive: true });
    new IntersectionObserver(([entry]) => bar.classList.toggle('show-resume', !entry.isIntersecting), { root: sc }).observe(actionsEl);
    // 从搜索打开时直接停到第一处命中，否则从开头看起。
    if (hits.length) stepHit(1);
    else updateHere();
  };
  return { box, rail, start };
}

/** 把正文中命中的词包进 mark；只生成文本节点，不拼接 HTML。 */
function markedText(text, re) {
  const el = h('div', { class: 'text' });
  if (!re) {
    el.textContent = text;
    return el;
  }
  let pos = 0;
  for (const m of text.matchAll(re)) {
    el.append(text.slice(pos, m.index), h('mark', { text: m[0] }));
    pos = m.index + m[0].length;
  }
  el.append(text.slice(pos));
  return el;
}

// 工具调用摘要优先取的字段：命令、路径、关键词等最能说明这次调用做了什么的内容。
const TOOL_ARG_KEYS = ['command', 'cmd', 'file_path', 'path', 'pattern', 'query', 'url', 'description', 'prompt'];

/** 工具调用的一行摘要。输入是 JSON 时取最能说明用途的字段，否则取原文开头。 */
function toolPreview(input) {
  let value = input;
  try {
    const obj = JSON.parse(input);
    if (obj && typeof obj === 'object') {
      value = TOOL_ARG_KEYS.map((k) => obj[k]).find((v) => typeof v === 'string')
        ?? Object.values(obj).find((v) => typeof v === 'string') ?? input;
    }
  } catch {
    // 不是 JSON(例如 shell 命令原文)，直接用原文。
  }
  return clip(String(value).replace(/\s+/g, ' ').trim(), 120);
}

/**
 * 单条信息。只含工具结果的信息标为“工具”：Claude Code 把工具结果记在用户角色下，按原角色显示会误以为是用户发言。
 * showDay 为 true 时时间前加日期(不是今年时显示完整日期)，否则只显示时分；完整时间始终用于朗读和悬停提示。
 */
function messageNode(msg, i, markRe, showDay) {
  const toolOnly = msg.blocks.length > 0 && msg.blocks.every((b) => b.type === 'tool_result');
  const role = toolOnly ? t('工具') : { user: t('用户'), assistant: t('助手'), system: t('系统') }[msg.role];
  let time = null;
  if (msg.ts) {
    const d = new Date(msg.ts);
    const full = fmtTime(msg.ts);
    const hm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
    const label = !showDay ? hm : d.getFullYear() === new Date().getFullYear() ? `${fmtDay(d)} ${hm}` : full;
    time = h('time', { datetime: d.toISOString(), title: full },
      h('span', { class: 'sr-only', text: full }), h('span', { 'aria-hidden': 'true', text: label }));
  }
  return h('article', { class: `msg ${toolOnly ? 'tool' : msg.role}`, 'data-i': i },
    h('header', {}, h('span', { class: 'role', text: role }), time),
    ...msg.blocks.map((b) => {
      switch (b.type) {
        case 'text': return markedText(b.text, markRe);
        case 'thinking': return h('details', {}, h('summary', { text: t('思考') }), h('pre', { text: b.text }));
        case 'tool_call': return h('details', {},
          h('summary', {}, h('span', { text: t('工具调用：{name}', { name: b.name }) }), h('span', { class: 'tool-arg', text: toolPreview(b.input) })),
          h('pre', { text: b.input }));
        case 'tool_result': return h('details', { class: b.is_error ? 'error-result' : '' },
          h('summary', { text: b.is_error ? t('工具结果(出错)') : t('工具结果') }), h('pre', { text: b.output }));
        default: return null;
      }
    }),
  );
}

// ---- 数据源页 ----

async function sourcesPage(main) {
  const sources = await api('/api/sources');
  const first = !sources.some((s) => s.imported);
  const rows = sources.map((s) => {
    const count = s.imported ? t('已索引 {n} 个会话', { n: s.session_count }) : s.exists ? t('发现 {n} 个会话，尚未导入', { n: s.found ?? 0 }) : t('未找到数据目录');
    const btns = s.imported
      ? h('button', { class: 'btn', onclick: () => requestSync(s.agent).then(() => toast(t('已开始同步 {name}', { name: s.name }))) }, t('立即同步'))
      : h('button', { class: 'btn primary', disabled: !s.exists, onclick: async (e) => {
        e.target.disabled = true;
        try {
          await api(`/api/sources/${s.agent}/import`, { method: 'POST', body: {} });
          toast(t('已开始导入 {name}', { name: s.name }));
          refreshSync();
          sourcesPage(main);
        } catch (err) {
          toast(err.message, true);
          e.target.disabled = false;
        }
      } }, t('导入'));
    return h('div', { class: 'row' },
      h('div', {},
        h('div', { class: 'name' }, agentIcon(s.agent), s.name, s.deletable ? null : h('span', { class: 'badge', text: t('不支持删除') })),
        h('div', { class: 'sub' }, h('span', { class: 'mono', text: s.home }), ' ', count),
        h('div', { class: 'sub', text: s.last_sync_at ? t('最近同步：{time}', { time: fmtTime(s.last_sync_at) }) : t('尚未同步') }),
        s.launch_error && !AGENT_SPECS[s.agent].desktop_app ? h('div', { class: 'error', text: t('{error}，恢复会话前请在“设置”中修改启动命令', { error: s.launch_error }) }) : null,
        s.last_error ? h('div', { class: 'error', text: s.last_error }) : null,
      ),
      h('div', { class: 'btns' }, btns),
    );
  });
  main.replaceChildren(h('div', { class: 'page' },
    h('h1', { text: first ? t('首次使用：选择要导入的 agent') : t('数据源') }),
    h('p', { class: 'lead', text: t('导入只读取各 agent 在本机保存的会话，不会修改它们。导入后按“设置”中的同步设置自动同步，也可以随时点“立即同步”。') }),
    h('div', { class: 'rows' }, ...rows),
    first ? null : h('p', {}, h('a', { href: '#/sessions' }, t('去搜索会话'))),
  ));
}

// ---- 清理页 ----

async function cleanupPage(main) {
  const deletable = Object.values(AGENT_SPECS).filter((a) => a.deletable).map((a) => a.id);
  // 两级删除：默认清理 agent 中的原始会话(本工具保留文字记录)；另一级只清理原始会话已不存在、只在本工具中保留的记录。
  const scopeAgent = h('input', { type: 'radio', name: 'cleanup-scope', checked: true });
  const scopeIndex = h('input', { type: 'radio', name: 'cleanup-scope' });
  const agentBoxes = deletable.map((a) => [a, h('input', { type: 'checkbox' })]);
  const empty = h('input', { type: 'checkbox' });
  const subOnly = h('input', { type: 'checkbox' });
  const before = h('input', { type: 'date', 'aria-label': t('最后更新早于') });
  const cwd = h('input', { type: 'text', placeholder: t('工作目录包含'), 'aria-label': t('工作目录包含') });
  const results = h('div', { class: 'cleanup-results' });
  // 作废提示放在预览之后并贴住窗口底部，出现时不挤动上方内容，滚到表格中间也看得到。
  const staleNote = h('p', { class: 'notice stale-note', hidden: true, role: 'status', text: t('条件已修改，上面的结果已过期，请重新预览。') });
  let preview = null; // 当前预览结果的容器；条件改动后整块变为不可操作

  const conditions = () => ({
    missing_only: scopeIndex.checked,
    agents: agentBoxes.filter(([, b]) => b.checked).map(([a]) => a),
    empty_only: empty.checked,
    subagents_only: subOnly.checked,
    before: before.value ? new Date(`${before.value}T00:00:00`).getTime() : null,
    cwd: cwd.value || null,
  });

  const runPreview = async () => {
    const body = conditions();
    try {
      const r = await api('/api/cleanup/preview', { method: 'POST', body });
      r.missingOnly = body.missing_only;
      const conditioned = body.agents.length > 0 || body.empty_only || body.subagents_only || body.before !== null || body.cwd !== null;
      renderPreview(r, conditioned);
    } catch (e) {
      toast(e.message, true);
    }
  };

  const renderPreview = (r, conditioned) => {
    // 没设任何条件时列出的是全部可清理的会话，默认都不勾选，避免一次确认就移走全部。
    const rows = r.items.map((it) => ({
      it, box: h('input', { type: 'checkbox', checked: conditioned, 'aria-label': t('选中“{title}”', { title: clip(it.session.title || t('未命名会话'), 60) }) }),
    }));
    const all = h('input', { type: 'checkbox', 'aria-label': t('全选') });
    const count = h('span', { class: 'hint' });
    const apply = h('button', { class: 'btn primary danger' });
    const sync = () => {
      const n = rows.filter((x) => x.box.checked).length;
      all.checked = n > 0 && n === rows.length;
      all.indeterminate = n > 0 && n < rows.length;
      apply.disabled = n === 0;
      apply.textContent = n ? t('将选中的 {n} 个移入回收区', { n }) : t('移入回收区');
      count.textContent = t('已选 {n} 个，共列出 {total} 个', { n, total: rows.length });
    };
    all.addEventListener('change', () => {
      rows.forEach((x) => (x.box.checked = all.checked));
      sync();
    });
    rows.forEach((x) => x.box.addEventListener('change', sync));
    apply.addEventListener('click', async () => {
      const chosen = rows.filter((x) => x.box.checked).map((x) => x.it);
      if (!chosen.length) return;
      const perAgent = {};
      chosen.forEach((it) => (perAgent[it.session.agent] = (perAgent[it.session.agent] ?? 0) + 1));
      const recent = chosen.filter((it) => it.session.updated_at && Date.now() - it.session.updated_at < RECENT_MS).length;
      const agents = Object.entries(perAgent).map(([a, n]) => t('{agent} {n} 个', { agent: AGENTS[a], n })).join(t('、'));
      const summary = t('将把选中的 {n} 个会话移入回收区：{agents}。可以在回收区还原。', { n: chosen.length, agents });
      const lines = [r.missingOnly
        ? t('{summary}它们的原始会话已不存在，在回收区彻底删除后，本工具中保留的记录也会删除，无法再搜索和查看。', { summary })
        : t('{summary}在回收区彻底删除后，原始会话从 agent 中删除，本工具仍保留对话文字。', { summary })];
      if (recent) lines.push({ text: t('其中 {n} 个会话最近 5 分钟内有更新，可能仍在运行。', { n: recent }), warn: true });
      if (r.total > r.items.length) lines.push(t('另有 {n} 个符合条件的会话没有列出，这次不会处理。', { n: r.total - r.items.length }));
      if (!(await confirmDialog(t('批量移入回收区'), lines, t('移入回收区'), true))) return;
      apply.disabled = true;
      try {
        const items = chosen.map((it) => ({ agent: it.session.agent, native_id: it.session.native_id, fingerprint: it.fingerprint }));
        const res = await api('/api/cleanup/apply', { method: 'POST', body: { items } });
        const failed = res.filter((x) => x.error);
        toast(failed.length ? t('已移入 {done} 个，{failed} 个失败：{error}', { done: res.length - failed.length, failed: failed.length, error: failed[0].error }) : t('已移入 {n} 个会话', { n: res.length }), failed.length > 0);
        runPreview();
      } catch (e) {
        toast(e.message, true);
        apply.disabled = false;
      }
    });
    sync();

    preview = h('div', { class: 'preview' },
      h('p', { class: 'lead', text: r.total > r.items.length ? t('符合条件的有 {total} 个会话，下面列出最早的 {n} 个。', { total: r.total, n: r.items.length }) : t('符合条件的有 {total} 个会话。', { total: r.total }) }),
      conditioned || !r.items.length ? null : h('p', { class: 'notice', text: t('没有设置任何条件，下面列出的是全部可清理的会话，默认都不勾选。') }),
      r.items.length ? h('table', { class: 'plain cleanup-table' },
        h('thead', {}, h('tr', {}, h('th', { class: 'check-cell' }, all), h('th', { text: t('会话') }), h('th', { text: 'Agent' }), h('th', { text: t('最后更新') }), h('th', { text: t('记录数') }))),
        h('tbody', {}, ...rows.map(({ it, box }) => h('tr', {},
          h('td', { class: 'check-cell' }, box),
          h('td', {},
            // 在新标签页打开会话，不打断这里的预览。
            h('a', { class: 'clamp-2', href: `#/sessions?s=${encodeURIComponent(key(it.session))}`, target: '_blank', rel: 'noopener', text: it.session.title || t('未命名会话') }),
            h('div', { class: 'hint mono clamp-1', title: it.session.cwd || null, text: it.session.cwd || '' })),
          h('td', { class: 'nowrap' }, agentIcon(it.session.agent), ' ', AGENTS[it.session.agent]),
          h('td', { class: 'nowrap', text: fmtTime(it.session.updated_at) }),
          h('td', { class: 'nowrap', text: t('{n} 条记录', { n: it.session.message_count }) }),
        )))) : null,
      r.items.length ? h('div', { class: 'apply-bar' }, count, apply) : null,
    );
    staleNote.hidden = true;
    results.replaceChildren(preview, staleNote);
  };

  // 预览之后再改条件，旧结果作废：变灰、不可操作，并提示重新预览。
  const markStale = () => {
    if (!preview) return;
    preview.inert = true;
    preview.classList.add('stale');
    staleNote.hidden = false;
  };
  const form = h('div', { class: 'form' },
    h('div', { class: 'field' }, h('span', { text: t('清理范围') }),
      h('label', { class: 'check' }, scopeAgent, t('agent 中的原始会话')),
      h('label', { class: 'check' }, scopeIndex, t('本工具中保留的记录')),
      h('span', { class: 'hint', text: t('前者删除后本工具仍保留对话文字；后者只列出原始会话已不存在的会话') })),
    h('div', { class: 'field' }, h('span', { text: 'Agent' }), ...agentBoxes.map(([a, b]) => h('label', { class: 'check' }, b, agentIcon(a), AGENTS[a])),
      h('span', { class: 'hint', text: t('不选表示全部') })),
    h('div', { class: 'field' }, h('span', { text: t('条件') }), h('label', { class: 'check' }, empty, t('空会话(没有用户提问)')), h('label', { class: 'check' }, subOnly, t('仅子代理会话'))),
    h('div', { class: 'field' }, h('span', { text: t('最后更新早于') }), before),
    h('div', { class: 'field' }, h('span', { text: t('工作目录') }), cwd),
    h('div', { class: 'actions' }, h('button', { class: 'btn primary', onclick: runPreview }, t('预览'))),
  );
  form.addEventListener('input', markStale);
  form.addEventListener('change', markStale);

  main.replaceChildren(h('div', { class: 'page' },
    h('h1', { text: t('清理') }),
    h('p', { class: 'lead', text: t('按条件找出要清理的会话，确认后移入回收区，可以在回收区还原或彻底删除。删除分两级：先从 agent 中删除原始会话，本工具仍保留对话文字；不再需要时，再删除本工具中保留的记录。') + t('{names} 的会话请在各自的应用中删除。', { names: Object.values(AGENT_SPECS).filter((a) => !a.deletable).map((a) => a.name).join(t('、')) }) }),
    form,
    results,
  ));
}

// ---- 回收区页 ----

async function trashPage(main) {
  const entries = await api('/api/trash');
  const stateText = { trashed: t('在回收区'), needs_attention: t('需要处理') };
  const act = (fn) => async (e) => {
    e.target.disabled = true;
    try {
      await fn();
      trashPage(main);
    } catch (err) {
      toast(err.message, true);
      e.target.disabled = false;
    }
  };
  // 清单没有源步骤，说明移入时原始会话已不存在，彻底删除的是本工具中保留的记录(第二级)。
  const indexOnly = (item) => !item.steps.length;
  const rows = entries.map((item) => h('div', { class: 'row' },
    h('div', {},
      h('div', { class: 'name' }, agentIcon(item.agent), h('span', { class: 'clamp-1', text: item.title || t('未命名会话') }),
        h('span', { class: item.state === 'needs_attention' ? 'badge warn' : 'badge', text: stateText[item.state] ?? item.state })),
      h('div', { class: 'sub' }, AGENTS[item.agent], t('，移入时间：'), fmtTime(item.trashed_at),
        indexOnly(item) ? t('，原始会话已不存在，彻底删除时删除本工具中的记录') : t('，彻底删除时删除原始会话，本工具保留对话文字')),
      item.cwd ? h('div', { class: 'sub mono', text: item.cwd }) : null,
      item.error ? h('div', { class: 'error', text: item.error }) : null,
    ),
    h('div', { class: 'btns' },
      item.state === 'trashed' ? h('button', { class: 'btn', onclick: act(async () => {
        await api(`/api/trash/${item.id}/restore`, { method: 'POST', body: {} });
        toast(t('已还原'));
      }) }, t('还原')) : null,
      item.state === 'needs_attention' ? h('button', { class: 'btn', onclick: act(async () => {
        await api(`/api/trash/${item.id}/retry`, { method: 'POST', body: {} });
        toast(t('已重试'));
      }) }, t('重试')) : null,
      item.state === 'trashed' ? h('button', { class: 'btn danger', onclick: async (e) => {
        const title = t('“{title}”', { title: clip(item.title || t('未命名会话'), 80) });
        const line = indexOnly(item)
          ? t('将永久删除本工具中保留的{title}的对话文字，删除后无法再搜索和查看。', { title })
          : t('将从 {agent} 中永久删除{title}的原始会话，无法还原。本工具仍保留对话文字，可以搜索和查看，但不能再恢复这个会话。', { agent: AGENTS[item.agent], title });
        if (!(await confirmDialog(t('彻底删除'), [line], t('彻底删除'), true))) return;
        await act(async () => {
          await api(`/api/trash/${item.id}`, { method: 'DELETE' });
          toast(indexOnly(item) ? t('已删除本工具中的记录') : t('已从 {agent} 中删除，本工具保留了对话文字', { agent: AGENTS[item.agent] }));
        })(e);
      } }, t('彻底删除')) : null,
    ),
  ));
  const clearAll = h('button', { class: 'btn danger', disabled: !entries.some((item) => item.state === 'trashed'), onclick: async () => {
    const trashed = entries.filter((item) => item.state === 'trashed');
    const records = trashed.filter(indexOnly).length;
    const parts = [
      trashed.length - records ? t('{n} 个从 agent 中删除原始会话，本工具保留对话文字', { n: trashed.length - records }) : '',
      records ? t('{n} 个删除本工具中保留的记录', { n: records }) : '',
    ].filter(Boolean).join(t('；'));
    if (!(await confirmDialog(t('清空回收区'), [t('回收区中的 {n} 个会话将被彻底删除，无法还原：{parts}。需要处理的条目会保留。', { n: trashed.length, parts })], t('清空回收区'), true))) return;
    try {
      const r = await api('/api/trash', { method: 'DELETE' });
      toast(r.errors.length ? t('已彻底删除 {done} 个，{failed} 个失败：{error}', { done: r.purged, failed: r.errors.length, error: r.errors[0] }) : t('已彻底删除回收区中的 {n} 个会话', { n: r.purged }), r.errors.length > 0);
      trashPage(main);
    } catch (e) {
      toast(e.message, true);
    }
  } }, t('清空回收区'));
  main.replaceChildren(h('div', { class: 'page' },
    h('h1', { text: t('回收区') }),
    h('p', { class: 'lead', text: t('移入回收区的会话可以还原到原位置。彻底删除分两级：原始会话还在的，删除 agent 中的原始会话，本工具仍保留对话文字，可以搜索和查看；原始会话已不存在的，删除本工具中保留的记录。彻底删除后无法还原。') }),
    h('div', { class: 'actions' }, clearAll),
    entries.length ? h('div', { class: 'rows' }, ...rows) : h('div', { class: 'empty', text: t('回收区是空的。') }),
  ));
}

// ---- 设置页 ----

async function settingsPage(main) {
  const s = await api('/api/settings');
  // 没安装的终端置灰并注明；当前已选的终端即使不可用也照常显示，并在下方说明原因。
  const problems = Object.fromEntries(s.terminals.map((x) => [x.id, x.error]));
  const select = h('select', { class: 'btn', 'aria-label': t('默认终端') },
    ...Object.entries(TERMINALS).map(([id, name]) => h('option', {
      value: id, selected: s.terminal === id, disabled: Boolean(problems[id]) && s.terminal !== id,
    }, problems[id] ? t('{name}(未安装)', { name }) : name)));
  const terminalProblem = h('div', { class: 'error', hidden: !problems[s.terminal], text: problems[s.terminal] || '' });
  let savedTerminal = s.terminal;
  select.addEventListener('change', async () => {
    try {
      await api('/api/settings', { method: 'PUT', body: { terminal: select.value } });
      savedTerminal = select.value;
      terminalProblem.hidden = true;
      toast(t('默认终端已改为 {name}', { name: TERMINALS[select.value] }));
    } catch (e) {
      select.value = savedTerminal;
      toast(e.message, true);
    }
  });
  // 同步设置与默认终端一样，改了就保存；失败时界面回到已保存的值。
  const onStart = h('input', { type: 'checkbox', checked: s.sync_on_start });
  onStart.addEventListener('change', async () => {
    try {
      await api('/api/settings', { method: 'PUT', body: { sync_on_start: onStart.checked } });
      toast(onStart.checked ? t('服务启动时会同步一次') : t('服务启动时不再同步'));
    } catch (e) {
      onStart.checked = !onStart.checked;
      toast(e.message, true);
    }
  });
  // 外观改了立即生效；保存失败时退回原来的外观。
  const themeNames = { system: t('跟随系统'), light: t('浅色'), dark: t('深色') };
  const theme = h('select', { class: 'btn', 'aria-label': t('外观') },
    ...Object.entries(themeNames).map(([id, name]) => h('option', { value: id, selected: s.theme === id }, name)));
  let savedTheme = s.theme;
  theme.addEventListener('change', async () => {
    applyTheme(theme.value);
    try {
      await api('/api/settings', { method: 'PUT', body: { theme: theme.value } });
      savedTheme = theme.value;
      toast(t('外观已改为{name}', { name: themeNames[theme.value] }));
    } catch (e) {
      theme.value = savedTheme;
      applyTheme(savedTheme);
      toast(e.message, true);
    }
  });
  // 语言保存后重新加载页面，界面文字与服务端返回的文字一起换成新语言。语言名称用各自的文字显示。
  const languageNames = { system: t('跟随系统'), zh: '中文', en: 'English' }; // i18n: 仅中文
  const language = h('select', { class: 'btn', 'aria-label': t('语言') },
    ...Object.entries(languageNames).map(([id, name]) => h('option', { value: id, selected: s.language === id }, name)));
  language.addEventListener('change', async () => {
    try {
      await api('/api/settings', { method: 'PUT', body: { language: language.value } });
      location.reload();
    } catch (e) {
      language.value = s.language;
      toast(e.message, true);
    }
  });
  const presets = [0, 1, 5, 10, 30, 60];
  // 配置文件里手工写了其他间隔时，也作为一个选项显示出来。
  if (!presets.includes(s.sync_interval_minutes)) presets.push(s.sync_interval_minutes);
  const interval = h('select', { class: 'btn', 'aria-label': t('定时同步') },
    ...presets.sort((x, y) => x - y).map((n) => h('option', { value: n, selected: n === s.sync_interval_minutes }, n ? t('每 {n} 分钟', { n }) : t('关闭'))));
  let savedInterval = s.sync_interval_minutes;
  interval.addEventListener('change', async () => {
    const n = Number(interval.value);
    try {
      await api('/api/settings', { method: 'PUT', body: { sync_interval_minutes: n } });
      savedInterval = n;
      autoSync = n > 0;
      toast(n ? t('已改为每 {n} 分钟同步一次', { n }) : t('已关闭定时同步'));
    } catch (e) {
      interval.value = savedInterval;
      toast(e.message, true);
    }
  });
  main.replaceChildren(h('div', { class: 'page' },
    h('h1', { text: t('设置') }),
    h('div', { class: 'form' },
      h('div', { class: 'field' }, h('span', { text: t('默认终端') }), select, terminalProblem,
        h('span', { class: 'hint', text: t('恢复会话与接续时在这个终端中打开，选择后立即生效。没安装的终端不能选。') })),
      h('div', { class: 'field' }, h('span', { text: t('启动时同步') }), h('label', { class: 'check' }, onStart, t('服务启动时同步一次已导入的 agent'))),
      h('div', { class: 'field' }, h('span', { text: t('定时同步') }), interval,
        h('span', { class: 'hint', text: t('只同步已导入的 agent，修改后立即生效。开启时页面切回前台也会同步一次。') })),
      h('div', { class: 'field' }, h('span', { text: t('外观') }), theme, h('span', { class: 'hint', text: t('跟随系统时随系统的浅色、深色设置自动切换') })),
      h('div', { class: 'field' }, h('span', { text: t('语言') }), language, h('span', { class: 'hint', text: t('跟随系统时使用 macOS 的首选语言，修改后页面会重新加载') })),
    ),
    h('h2', { text: t('启动命令') }),
    h('p', { class: 'lead', text: t('恢复会话与接续时用这条命令启动 agent，会话参数(例如 --resume 和会话 ID)接在后面。') }),
    h('ul', { class: 'notes' },
      h('li', { text: t('可以填你自己的启动脚本，也可以带固定参数，例如 CC 或 claude --model opus。') }),
      h('li', { text: t('留空则使用下方配置文件中的命令行程序。') }),
      h('li', { text: t('命令不经过 shell 执行，环境变量赋值、$HOME 等写法不会生效，需要时请写成启动脚本。') }),
      h('li', { text: t('命令名按服务启动时的 PATH 查找，保存后立即生效。') }),
    ),
    // 用桌面版打开的 agent 不用启动命令，不列出。
    h('div', { class: 'rows' }, ...s.agents.filter((a) => !AGENT_SPECS[a.agent].desktop_app).map(launchRow)),
    h('h2', { text: t('配置文件') }),
    h('p', { class: 'lead', text: t('以下配置只能在配置文件中修改，修改后重启服务生效。命令行程序在未设置启动命令时使用，Codex 删除会话时也会用它。当前端口：{port}。', { port: s.port }) }),
    h('table', { class: 'plain' },
      h('thead', {}, h('tr', {}, h('th', { text: 'Agent' }), h('th', { text: t('数据目录') }), h('th', { text: t('命令行程序') }))),
      h('tbody', {}, ...s.agents.map((a) => h('tr', {},
        h('td', { class: 'nowrap' }, agentIcon(a.agent), ' ', a.name),
        h('td', { class: 'mono', text: a.home }),
        h('td', { class: 'mono', text: a.bin }),
      )))),
  ));
}

/** 设置页中一个 agent 的启动命令行：输入框、解析结果与保存按钮。内容没有改动时“保存”不可点。 */
function launchRow(a) {
  let saved = a.launch;
  const input = h('input', { type: 'text', class: 'cmd-input', value: a.launch, placeholder: a.bin, spellcheck: 'false', autocomplete: 'off', 'aria-label': t('{name} 的启动命令', { name: a.name }) });
  const status = h('div', {});
  const showStatus = (agent) => status.replaceChildren(agent.launch_error
    ? h('div', { class: 'error', text: agent.launch_error })
    : h('div', { class: 'sub' }, t('将执行：'), h('span', { class: 'mono', text: agent.launch_program })));
  showStatus(a);
  const save = h('button', { class: 'btn', type: 'button', disabled: true }, t('保存'));
  const syncDirty = () => (save.disabled = input.value.trim() === saved.trim());
  const submit = async () => {
    if (save.disabled) return;
    save.disabled = true;
    try {
      const s = await api('/api/settings', { method: 'PUT', body: { launch: { [a.agent]: input.value } } });
      const updated = s.agents.find((x) => x.agent === a.agent);
      saved = updated.launch;
      input.value = updated.launch;
      showStatus(updated);
      toast(updated.launch ? t('已保存 {name} 的启动命令', { name: a.name }) : t('{name} 已恢复使用 {bin}', { name: a.name, bin: a.bin }));
    } catch (e) {
      toast(e.message, true);
    } finally {
      syncDirty();
    }
  };
  save.addEventListener('click', submit);
  input.addEventListener('input', syncDirty);
  input.addEventListener('keydown', (e) => { if (e.key === 'Enter') submit(); });
  return h('div', { class: 'row' },
    h('div', { class: 'launch-cell' },
      h('div', { class: 'name' }, agentIcon(a.agent), a.name),
      input,
      status,
    ),
    h('div', { class: 'btns' }, save),
  );
}

// ---- 接口页 ----
// 写给 Raycast、Alfred 和脚本的接入说明。路由或请求、响应结构有改动时同步修改这里(路由见 src/web/mod.rs 的 router)。

/** 可复制的代码块；label 显示在代码上方，说明这段代码用在哪里。 */
function codeBlock(label, code) {
  const copy = h('button', { class: 'btn small', type: 'button' }, t('复制'));
  copy.addEventListener('click', () => copyText(code).then(() => toast(t('已复制')), () => toast(t('复制失败，请手动选择文字复制'), true)));
  return h('div', { class: 'code' }, h('div', { class: 'code-head' }, h('span', { text: label }), copy), h('pre', { text: code }));
}

/** 说明文字中用反引号括起的部分显示为代码，例如 `GET /api/sessions`；只生成文本节点，不解析 HTML。 */
function rich(text) {
  return text.split('`').map((part, i) => (i % 2 ? h('code', { text: part }) : part));
}

/** 接口列表。token 为 true 表示要带令牌请求头；params 为 [名称, 说明]。 */
const API_GROUPS = [
  [t('搜索与会话'), [
    {
      method: 'GET', path: '/api/sessions',
      desc: t('搜索会话。有关键词时默认按相关度排序：命中位置为主(标题或别名 > 首条提问 > 你的输入 > AI 回复 > 其他内容)，最近更新的会话适当靠前；没有关键词时按最后更新时间倒序。返回 `{ total, items }`，items 中每条为 `{ meta, alias, status, snippet, match }`：meta 为会话信息；alias 为本工具中的别名，没有时为 `null`，显示时优先于 meta.title；status 为 `active`(原始会话存在)或 `missing`(原始会话已不存在，只能查看)；snippet 为命中摘要 `{ text, highlights }`，highlights 是按字符计的 `[起, 止)` 区间；match 为最好的命中位置：`title`、`first_prompt`、`user`、`assistant`、`other`，没有关键词时为 `null`。'),
      params: [
        ['q', t('关键词，匹配标题和对话内容；多个关键词用空格分隔，用双引号括起来的算一个词，最多 200 个字符。为空时返回全部会话')],
        ['agents', t('只看这些 agent，逗号分隔，例如 `claude,codex`')],
        ['cwd', t('工作目录包含这段文字')],
        ['days', t('只看最近 N 天更新过的会话')],
        ['sort', t('排序：`relevance`(默认，按相关度)或 `updated`(按最后更新时间倒序)；没有关键词时总是按最后更新时间')],
        ['subagents', t('为 `true` 时包含子代理会话，默认不包含')],
        ['status', t('逗号分隔的状态：`active`、`missing`、`trashed`(在回收区中)，默认 `active,missing`')],
        [t('offset、limit'), t('分页；limit 默认 50，最大 200')],
      ],
    },
    {
      method: 'GET', path: '/api/sessions/{agent}/{id}',
      desc: t('会话详情：`session`(会话信息)、`alias`(别名，没有时为 `null`)、`status`、`fingerprint`(移入回收区时要用)、`completeness_label`(内容完整度)、`load_error`(读取原始会话失败的原因，此时使用索引中的正文)和 `messages`。messages 中每条为 `{ role, ts, blocks }`，role 为 `user`、`assistant` 或 `system`；blocks 中每块的 type 为 `text`、`thinking`、`tool_call` 或 `tool_result`，思考与工具内容超过 4096 字节时截断。'),
    },
    {
      method: 'POST', path: '/api/sessions/{agent}/{id}/launch', token: true,
      desc: t('在默认终端中恢复会话。请求体 `{ "dry_run": false }` 可省略；dry_run 为 `true` 时只生成命令，不打开终端。请求体可以带 `"fork": true`：基于这个会话开一个新会话，原会话不变。Claude Code、Grok Build 用 `--fork-session`，Codex 用 `codex fork`，OpenCode 用精简界面 `mini --fork`，Gemini CLI 没有 fork 命令，改为导入会话文件，只带文字消息；ZCode、Antigravity 不能从命令行 fork，返回 409。ZCode 恢复时在桌面版中打开会话的工作目录，不打开终端。返回 `{ launched, command, error }`：launched 为 `false` 时 error 说明终端没能打开的原因，command 可以复制到终端执行，只能使用一次。会话在回收区中、原始会话已不存在、没有记录工作目录或工作目录已不存在、找不到启动命令、Gemini 的自动清理没有关闭时返回 409，error 说明原因。'),
    },
    {
      method: 'GET', path: '/api/sessions/{agent}/{id}/export',
      desc: t('以附件形式下载对话记录。参数 format 为 `md`(默认，Markdown)或 `json`。'),
    },
    {
      method: 'POST', path: '/api/sessions/{agent}/{id}/handoff', token: true,
      desc: t('把会话接续到另一个 agent：写入交接文件，并在终端中启动目标 agent。请求体 `{ "target": "codex", "dry_run": false }`，返回值与恢复会话相同，另有 `handoff_file`(交接文件路径)。目标用桌面版打开时(`/api/agents` 中 desktop_app 为 true，目前是 ZCode)，在桌面版中打开原工作目录，交接提示复制到剪贴板，不打开终端。'),
    },
    {
      method: 'PUT', path: '/api/sessions/{agent}/{id}/alias', token: true,
      desc: t('给会话起别名。请求体 `{ "alias": "…" }`，去掉首尾空白后为空表示删除别名，最多 80 个字。别名只保存在本工具中，不改动 agent 的会话，搜索时按标题计。返回 `{ alias }`；会话不存在时返回 404。'),
    },
    {
      method: 'POST', path: '/api/sessions/{agent}/{id}/trash', token: true,
      desc: t('把会话移入回收区。请求体 `{ "fingerprint": "…" }`，取详情中的 fingerprint；会话在此之后有更新时返回 409。返回 `{ entry }`(回收区条目 ID)。`/api/agents` 中 deletable 为 false 的 agent(目前是 OpenCode、ZCode、Antigravity)不支持。'),
    },
  ]],
  [t('数据源与同步'), [
    { method: 'GET', path: '/api/agents', desc: t('支持的 agent，顺序即页面展示顺序。每项 `{ id, name, icon, icon_dark, deletable, forkable, desktop_app, fork_note }`：id 是接口中使用的标识；icon、icon_dark 是 `/assets/icons/<名>.svg` 的图标名(深色版可能为 `null`)；deletable 表示能否在本工具中删除；forkable 表示能否从命令行 fork；desktop_app 表示它没有可用的命令行界面，恢复和接续都在它的桌面版中打开会话的工作目录(接续时交接提示复制到剪贴板)，不打开终端；fork_note 说明这家 fork 方式与其他几家的不同或不能 fork 时的替代办法，没有时为 `null`。') },
    { method: 'GET', path: '/api/sources', desc: t('各 agent 的检测结果，以及是否已导入、会话数、上次同步时间和错误。') },
    { method: 'POST', path: '/api/sources/{agent}/import', token: true, desc: t('导入一个 agent 并开始同步。') },
    { method: 'POST', path: '/api/sync', token: true, desc: t('立即同步。请求体 `{ "agent": "claude" }` 只同步这一个，省略时同步全部已导入的 agent；加上 `"wait": true` 时等这次同步完成再返回，适合刷新后马上重新搜索。返回同步进度，结构同下。') },
    { method: 'GET', path: '/api/sync/status', desc: t('同步进度 `{ running, current, done, total, last }`，last 为各 agent 最近一次同步的结果。') },
  ]],
  [t('清理与回收区'), [
    { method: 'POST', path: '/api/cleanup/preview', token: true, desc: t('按条件预览可清理的会话，最多 1000 条。请求体字段都可省略：`missing_only`(为 `true` 时只选原始会话已不存在、只在本工具中保留的会话，默认只选原始会话仍存在的)、`agents`、`empty_only`、`subagents_only`、`before`(只选这个毫秒时间之前更新的)、`cwd`。') },
    { method: 'POST', path: '/api/cleanup/apply', token: true, desc: t('把预览中的会话移入回收区。请求体 `{ "items": [{ "agent", "native_id", "fingerprint" }] }`，返回每条的结果。') },
    { method: 'GET', path: '/api/trash', desc: t('回收区中的条目；`steps` 为空表示移入时原始会话已不存在，彻底删除的是本工具中的记录。') },
    { method: 'POST', path: '/api/trash/{entry}/restore', token: true, desc: t('还原条目。会话原来的位置已有文件、条目当前不能还原时返回 409。') },
    { method: 'POST', path: '/api/trash/{entry}/retry', token: true, desc: t('重试需要处理的条目。') },
    { method: 'DELETE', path: '/api/trash/{entry}', token: true, desc: t('彻底删除条目，无法还原。原始会话还在时删除 agent 中的原始数据，本工具保留对话文字，会话变为 `missing`；移入时原始会话已不存在(条目的 `steps` 为空)时删除本工具中的记录。') },
    { method: 'DELETE', path: '/api/trash', token: true, desc: t('彻底删除回收区中的全部条目，规则同上，需要处理的条目保留。返回 `{ purged, errors }`。') },
  ]],
  [t('设置'), [
    { method: 'GET', path: '/api/settings', desc: t('默认终端、各终端能否使用(`terminals`：每项 `{ id, error }`，error 为 `null` 表示可用，否则是不能用的原因)、端口、同步设置、外观、语言，以及各 agent 的数据目录、命令行程序和启动命令。') },
    { method: 'PUT', path: '/api/settings', token: true, desc: t('修改设置，字段都可省略：`terminal`(`terminal`、`iterm2`、`ghostty` 或 `cmux`)、`launch`(各 agent 的启动命令，例如 `{ "claude": "claude --model opus" }`)、`sync_on_start`、`sync_interval_minutes`(0 表示关闭，最大 1440)、`theme`(`system`、`light` 或 `dark`)、`language`(`system`、`zh` 或 `en`)。选了不能用的终端时返回 400，不保存。其他设置只能在配置文件中修改。') },
  ]],
];

/** 一个接口：方法、路径、是否要令牌、说明与参数。 */
function apiRow(e) {
  return h('div', { class: 'api-row' },
    h('div', { class: 'api-sig' },
      h('span', { class: `method ${e.method.toLowerCase()}`, text: e.method }),
      h('code', { text: e.path }),
      e.token ? h('span', { class: 'badge', text: t('需要令牌') }) : null,
    ),
    h('p', {}, ...rich(e.desc)),
    e.params ? h('table', { class: 'plain params' },
      h('tbody', {}, ...e.params.map(([name, note]) => h('tr', {}, h('td', { class: 'mono nowrap', text: name }), h('td', {}, ...rich(note)))))) : null,
  );
}

/** Alfred Script Filter：用 macOS 自带的 JavaScript for Automation 请求搜索接口，不依赖其他程序。 */
function alfredFilter(base) {
  return [
    "ObjC.import('Foundation');",
    `const BASE = '${base}';`,
    `const AGENTS = ${JSON.stringify(AGENTS)};`,
    '',
    'function run(argv) {',
    "  const q = (argv[0] || '').trim();",
    "  const data = $.NSData.dataWithContentsOfURL($.NSURL.URLWithString(BASE + '/api/sessions?limit=30&q=' + encodeURIComponent(q)));",
    "  if (data.isNil()) return JSON.stringify({ items: [{ title: '" + t('agent-session-index 服务没有运行') + "', subtitle: '" + t('请先启动 agent-session-index') + "', valid: false }] });",
    '  const page = JSON.parse($.NSString.alloc.initWithDataEncoding(data, $.NSUTF8StringEncoding).js);',
    "  if (!page.items) return JSON.stringify({ items: [{ title: page.error || '" + t('搜索失败') + "', valid: false }] });",
    '  const items = page.items.map(({ meta, alias, status }) => ({',
    "    title: alias || meta.title || '" + t('未命名会话') + "',",
    "    subtitle: status === 'active' ? AGENTS[meta.agent] + '  ' + (meta.cwd || '') : '" + t('原始会话已不存在，按住 ⌘ 在网页中查看') + "',",
    "    arg: meta.agent + '/' + encodeURIComponent(meta.native_id),",
    "    valid: status === 'active',",
    "    mods: { cmd: { valid: true, subtitle: '" + t('在网页中查看') + "', arg: BASE + '/#/sessions?q=' + encodeURIComponent(q) + '&s=' + encodeURIComponent(meta.agent + '/' + meta.native_id) } },",
    '  }));',
    "  return JSON.stringify({ items: items.length ? items : [{ title: q ? '" + t('没有匹配的会话') + "' : '" + t('还没有会话') + "', valid: false }] });",
    '}',
  ].join('\n');
}

/** Alfred Run Script：取令牌后调用恢复接口，输出一句结果说明。 */
function alfredRun(base) {
  return [
    `base='${base}'`,
    'token=$(/usr/bin/curl -fs "$base/" | /usr/bin/sed -n \'s/.*name="agent-session-index-token" content="\\([^"]*\\)".*/\\1/p\')',
    "[ -n \"$token\" ] || { echo '" + t('agent-session-index 服务没有运行') + "'; exit 0; }",
    'resp=$(/usr/bin/curl -sS -X POST "$base/api/sessions/$1/launch" -H "X-Agent-Session-Index-Token: $token" -H \'Content-Type: application/json\' -d \'{}\')',
    'err=$(printf \'%s\' "$resp" | /usr/bin/sed -n \'s/.*"error":"\\([^"]*\\)".*/\\1/p\')',
    "if [ -n \"$err\" ]; then echo \"$err\"; else echo '" + t('已在终端中恢复会话') + "'; fi",
  ].join('\n');
}

/** Raycast 扩展里调用接口的两个函数(TypeScript)。 */
function raycastClient(base) {
  return [
    `const BASE = '${base}';`,
    '',
    `/** ${t('搜索会话；q 为空时返回最近更新的会话。')} */`,
    'export async function searchSessions(q: string, signal?: AbortSignal) {',
    "  const resp = await fetch(`${BASE}/api/sessions?${new URLSearchParams({ q, limit: '50' })}`, { signal });",
    '  const data = await resp.json();',
    '  if (!resp.ok) throw new Error(data.error);',
    '  return data as {',
    '    total: number;',
    '    items: { meta: { agent: string; native_id: string; title: string; cwd: string | null; updated_at: number | null }; alias?: string | null; status: string }[];',
    '  };',
    '}',
    '',
    `/** ${t('在终端中恢复会话；dryRun 为 true 时只返回一次性命令，不打开终端。')} */`,
    'export async function launchSession(agent: string, nativeId: string, dryRun = false) {',
    '  for (let attempt = 0; ; attempt++) {',
    '    const home = await (await fetch(`${BASE}/`)).text();',
    '    const token = home.match(/name="agent-session-index-token" content="([^"]+)"/)?.[1] ?? \'\';',
    '    const resp = await fetch(`${BASE}/api/sessions/${agent}/${encodeURIComponent(nativeId)}/launch`, {',
    "      method: 'POST',",
    "      headers: { 'X-Agent-Session-Index-Token': token, 'Content-Type': 'application/json' },",
    '      body: JSON.stringify({ dry_run: dryRun }),',
    '    });',
    `    if (resp.status === 403 && attempt === 0) continue; // ${t('服务重启过，令牌已变，重取一次')}`,
    '    const data = await resp.json();',
    '    if (!resp.ok) throw new Error(data.error);',
    '    return data as { launched: boolean; command: string; error: string | null };',
    '  }',
    '}',
  ].join('\n');
}

/** 命令行示例：搜索、取令牌后只生成恢复命令、导出。 */
function curlExamples(base) {
  return [
    `# ${t('搜索标题或对话内容包含“{q}”的会话', { q: t('支付 回调') })}`,
    `curl -sG '${base}/api/sessions' --data-urlencode 'q=${t('支付 回调')}' -d limit=5`,
    '',
    `# ${t('取令牌，再只生成恢复命令(不打开终端)；去掉 dry_run 即在终端中恢复')}`,
    `token=$(curl -s '${base}/' | sed -n 's/.*name="agent-session-index-token" content="\\([^"]*\\)".*/\\1/p')`,
    `curl -s -X POST '${base}/api/sessions/claude/${t('会话ID')}/launch' -H "X-Agent-Session-Index-Token: $token" -H 'Content-Type: application/json' -d '{"dry_run":true}'`,
    '',
    `# ${t('导出为 Markdown')}`,
    `curl -s '${base}/api/sessions/claude/${t('会话ID')}/export?format=md' -o session.md`,
  ].join('\n');
}

function apiPage(main) {
  const base = location.origin;
  const port = location.port;
  const note = (text) => h('li', {}, ...rich(text));
  const lead = (text) => h('p', { class: 'lead' }, ...rich(text));
  main.replaceChildren(h('div', { class: 'page doc' },
    h('h1', { text: t('接口') }),
    lead(t('本机的其他程序，例如 Raycast、Alfred 或你自己的脚本，可以通过下面的接口搜索会话、在终端中恢复会话。服务只监听本机，当前地址是 `{base}`。', { base })),

    h('h2', { text: t('接入规则') }),
    h('ul', { class: 'notes' },
      note(t('GET 请求直接调用，不需要令牌。')),
      note(t('POST、PUT、DELETE 请求要带请求头 `X-Agent-Session-Index-Token`。令牌每次启动服务都会变，写在首页的 `<meta name="agent-session-index-token" content="…">` 中：先请求首页取出令牌再调用；返回 403 说明服务重启过，重新取一次令牌即可。')),
      note(t('请求头 Host 只能是 `127.0.0.1:{port}` 或 `localhost:{port}`。浏览器以外的程序不要带 Origin 请求头，带了就必须是本服务的地址。', { port })),
      note(t('请求体和响应都是 JSON(导出除外)。出错时返回 `{ "error": "说明" }`：400 参数不对，403 令牌或来源不对，404 会话或 agent 不存在，409 当前状态不允许(例如原始会话已不存在)，500 内部错误。')),
      note(t('会话由 agent 和 native_id 确定，agent 取值为 {ids}；native_id 放进路径时要做 URL 编码。时间都是毫秒时间戳。', {
        ids: Object.keys(AGENTS).map((id) => `\`${id}\``).join(t('、')),
      })),
      note(t('在网页中打开某个会话：`{base}/#/sessions?q={keyword}&s=agent/native_id`，q 可省略；带上 q 时会高亮关键词并停在第一处命中。', { base, keyword: t('关键词') })),
    ),

    h('h2', { text: t('不写代码：在网页中搜索') }),
    lead(t('Raycast 新建 Quicklink，Alfred 在 Features > Web Search 中添加自定义搜索，链接分别填下面的地址。之后输入关键词就会打开网页并搜索。')),
    codeBlock(t('Raycast Quicklink 链接'), `${base}/#/sessions?q={argument name="${t('关键词')}"}`),
    codeBlock(t('Alfred 自定义搜索地址'), `${base}/#/sessions?q={query}`),

    h('h2', { text: t('Alfred：搜索并直接恢复会话') }),
    h('ol', { class: 'steps' },
      note(t('新建一个空白 Workflow，添加 Inputs > Script Filter：Keyword 填 `as`(可以自定)，Language 选 `/usr/bin/osascript (JS)`，选择 with input as argv，不要勾选 Alfred filters results，Script 填下面的第一段代码。')),
      note(t('添加 Actions > Run Script：Language 选 `/bin/zsh`，选择 with input as argv，Script 填第二段代码，再从 Script Filter 连线到它。')),
      note(t('在 Run Script 后连一个 Outputs > Post Notification，Text 填 `{query}`，用来显示恢复结果。')),
      note(t('按住 ⌘ 回车在网页中查看：添加 Actions > Open URL，URL 填 `{query}`，从 Script Filter 连线过去时修饰键选 ⌘。')),
    ),
    codeBlock(t('Script Filter 代码'), alfredFilter(base)),
    codeBlock(t('Run Script 代码'), alfredRun(base)),

    h('h2', { text: t('Raycast 扩展') }),
    lead(t('本项目仓库的 `raycast/` 目录有现成的 Raycast 扩展，可以搜索、恢复和 fork 会话，安装方法见 README。要自己写扩展时，可以参考下面两个函数：输入变化时调用 `searchSessions`，回车时调用 `launchSession`。Raycast 扩展中的 fetch 不带 Origin 请求头，可以直接调用写接口。')),
    codeBlock(t('Raycast 扩展代码(TypeScript)'), raycastClient(base)),

    h('h2', { text: t('命令行示例') }),
    lead(t('以下命令在 zsh 或 bash 中执行，fish 不支持其中的变量写法。把“{id}”换成实际的 native_id。', { id: t('会话ID') })),
    codeBlock(t('命令行示例'), curlExamples(base)),

    h('h2', { text: t('全部接口') }),
    lead(t('路径中的 `{agent}`、`{id}`、`{entry}` 分别替换为 agent 取值、会话的 native_id 和回收区条目 ID。首页 `GET /` 返回网页本身，其中包含令牌。')),
    ...API_GROUPS.flatMap(([title, items]) => [h('h3', { text: title }), h('div', { class: 'rows api-list' }, ...items.map(apiRow))]),
  ));
}

// ---- 启动 ----

document.title = t('Agent 会话索引');
shell();
route();
refreshSync();
api('/api/settings').then((s) => (autoSync = s.sync_interval_minutes > 0)).catch(() => {});
