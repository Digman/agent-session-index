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

/**
 * 一组勾选框：维护已选的键、三态全选框和 Shift 范围勾选。onChange() 在勾选变化后调用。
 * picked 可以包含当前没有列出的键(例如“选择全部符合条件的”)；全选框只作用于 setKeys 设定的当前列出的键。
 * 返回 { picked, master, box(key, label), setKeys(keys), toggle(key, range), set(keys, on), clear() }。
 */
function checkGroup(onChange) {
  const picked = new Set();
  const boxes = new Map(); // 键 → 当前显示的勾选框
  let keys = [];
  let anchor = null; // 上次勾选的键，Shift 范围勾选从这里开始
  const master = h('input', { type: 'checkbox', class: 'pick', 'aria-label': t('全选') });
  const refresh = () => {
    const n = keys.filter((k) => picked.has(k)).length;
    master.checked = n > 0 && n === keys.length;
    master.indeterminate = n > 0 && n < keys.length;
    for (const [k, b] of boxes) b.checked = picked.has(k);
  };
  const set = (list, on) => {
    list.forEach((k) => (on ? picked.add(k) : picked.delete(k)));
    refresh();
    onChange();
  };
  // range 为 true 且上次勾选的键仍在列表中时，把两者之间(含两端)都设为 on。
  const apply = (key, on, range) => {
    const a = keys.indexOf(anchor);
    const b = keys.indexOf(key);
    const list = range && a >= 0 && b >= 0 ? keys.slice(Math.min(a, b), Math.max(a, b) + 1) : [key];
    anchor = key;
    set(list, on);
  };
  const box = (key, label) => {
    const el = h('input', { type: 'checkbox', class: 'pick', 'aria-label': label, checked: picked.has(key) });
    // 只勾选，不触发所在行的点击(打开详情)。点击时勾选框已切换，按切换后的状态处理。
    el.addEventListener('click', (e) => {
      e.stopPropagation();
      apply(key, el.checked, e.shiftKey);
    });
    boxes.set(key, el);
    return el;
  };
  master.addEventListener('change', () => set(keys, master.checked));
  return {
    picked,
    master,
    box,
    setKeys(list) {
      keys = list;
      for (const k of [...boxes.keys()]) if (!list.includes(k)) boxes.delete(k);
      refresh();
    },
    toggle: (key, range = false) => apply(key, !picked.has(key), range),
    set,
    clear() {
      picked.clear();
      anchor = null;
      refresh();
      onChange();
    },
  };
}

// 批量操作分批发送的条数，每批完成后刷新进度。Codex 会话每个要调用一次 Codex 命令行(约 1 秒)，5 个一批约 5 秒刷新一次。
const BATCH_CHUNK = 5;

/**
 * 分批执行批量操作：items 每 BATCH_CHUNK 个一批交给 send(chunk)，send 返回这一批每条的结果数组。
 * 每批完成后调用 onProgress(已处理数)；shouldStop() 为真时在当前批完成后停止。
 * 返回 { results, stopped, error }：请求出错时停止，error 为该错误，results 为出错前已完成的结果。
 */
async function runInChunks(items, send, onProgress, shouldStop) {
  const results = [];
  for (let i = 0; i < items.length; i += BATCH_CHUNK) {
    if (shouldStop()) return { results, stopped: true, error: null };
    try {
      results.push(...(await send(items.slice(i, i + BATCH_CHUNK))));
    } catch (e) {
      return { results, stopped: true, error: e };
    }
    onProgress(results.length);
  }
  return { results, stopped: false, error: null };
}

/** 批量操作的进度：文字、进度条与“停止”按钮(在当前一批完成后停止)。返回 { el, update(done), stopped() }。 */
function batchProgress(label, total) {
  let stop = false;
  const text = h('span', { class: 'batch-text' });
  const meter = h('progress', { max: String(total), value: '0' });
  const stopBtn = h('button', { class: 'btn sm', type: 'button' }, t('停止'));
  stopBtn.addEventListener('click', () => {
    stop = true;
    stopBtn.disabled = true;
    stopBtn.textContent = t('正在停止…');
  });
  const update = (done) => {
    meter.value = done;
    text.textContent = t('{label} {done}/{total}…', { label, done, total });
  };
  update(0);
  return { el: h('div', { class: 'batch-progress', role: 'status' }, text, meter, stopBtn), update, stopped: () => stop };
}

/** 分批操作被停止或出错时附在结果提示后的说明；正常完成时为空。 */
function interruptNote(run, total) {
  if (run.error) return t('处理 {done} 个后出错，已停止：{error}', { done: run.results.length, error: run.error.message });
  if (run.stopped) return t('已停止，还有 {n} 个没有处理', { n: total - run.results.length });
  return '';
}

/**
 * 导出会话：只有 1 个时下载单个文件；多个时请求 POST /api/export 打包成 zip，按响应中的文件名下载。
 * items 为 [{ agent, native_id }]，format 为 'md' 或 'json'。
 */
async function downloadExport(items, format) {
  const save = (href, name) => {
    const a = h('a', { href, download: name });
    document.body.append(a);
    a.click();
    a.remove();
  };
  if (items.length === 1) {
    save(`/api/sessions/${items[0].agent}/${encodeURIComponent(items[0].native_id)}/export?format=${format}`, '');
    return;
  }
  toast(t('正在打包 {n} 个会话…', { n: items.length }));
  try {
    const resp = await fetch('/api/export', {
      method: 'POST',
      headers: { 'X-Agent-Session-Index-Token': TOKEN, 'Content-Type': 'application/json' },
      body: JSON.stringify({ items, format }),
    });
    if (!resp.ok) {
      const data = await resp.json().catch(() => ({}));
      throw new Error(resp.status === 403 ? t('服务已重启或页面已过期，请刷新页面后重试') : data.error || t('请求失败({status})', { status: resp.status }));
    }
    // 服务返回 attachment; filename="agent-sessions-…zip"，去掉文件名两侧的引号。
    const name = (resp.headers.get('Content-Disposition') || '').split('filename=')[1]?.slice(1, -1) || 'agent-sessions.zip';
    const url = URL.createObjectURL(await resp.blob());
    save(url, name);
    setTimeout(() => URL.revokeObjectURL(url), 10_000);
    toast(t('已导出 {n} 个会话', { n: items.length }));
  } catch (e) {
    toast(e.message, true);
  }
}

let exportMenuSeq = 0;

/** “导出”按钮与弹出菜单(Markdown、JSON)；getItems() 在选格式时返回要导出的会话 [{ agent, native_id }]。 */
function exportMenu(getItems, cls = 'btn sm') {
  const id = `export-menu-${++exportMenuSeq}`;
  const menu = h('div', { class: 'menu', id, popover: 'auto', role: 'menu' },
    ...[['md', 'Markdown'], ['json', 'JSON']].map(([format, label]) => h('button', {
      type: 'button', role: 'menuitem',
      onclick: () => { menu.hidePopover(); downloadExport(getItems(), format); },
    }, label)));
  const btn = h('button', { class: cls, type: 'button', popovertarget: id, 'aria-haspopup': 'menu' }, t('导出'));
  // 弹出层在顶层显示，打开前按按钮的位置定位：右边与按钮对齐，放在按钮下方。
  menu.addEventListener('beforetoggle', (e) => {
    if (e.newState !== 'open') return;
    const r = btn.getBoundingClientRect();
    menu.style.top = `${r.bottom + 4}px`;
    menu.style.right = `${Math.max(8, innerWidth - r.right)}px`;
  });
  // 打开后才能量出菜单高度：下方放不下(例如贴在窗口底部的操作栏)时改为在按钮上方展开。
  menu.addEventListener('toggle', (e) => {
    if (e.newState !== 'open' || menu.getBoundingClientRect().bottom <= innerHeight - 8) return;
    menu.style.top = `${Math.max(8, btn.getBoundingClientRect().top - menu.offsetHeight - 4)}px`;
  });
  return h('span', { class: 'menu-wrap' }, btn, menu);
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

// 每次切换页面加一；异步操作返回时据此判断发起时的页面是否仍有效，页面已切换就不再改动页面和地址。
let routeSeq = 0;

async function route() {
  routeSeq += 1;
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
// 批量勾选：group 为会话页的勾选组件；picked 为已选会话的数据(键同 key(meta))，含“选择全部符合条件的”取回的没有列出的会话；
// rowErrors 为批量操作失败的原因；selecting 为窄屏的勾选模式(600px 及以下勾选框默认隐藏)。
search.group = null;
search.picked = new Map();
search.rowErrors = new Map();
search.selecting = false;
// busy 为批量操作进行中：选择栏显示进度，列表不可操作。
search.busy = false;
// “选择全部符合条件的”一次最多选中的会话数，与接口 /api/sessions/matching 的上限一致。
const MATCHING_LIMIT = 1000;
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
  // 排序只改变顺序，不清空已选。
  sort.addEventListener('change', () => { search.sort = sort.value; runSearch(true, false, true); });
  search.group = checkGroup(onPicked);
  search.picked.clear();
  search.rowErrors.clear();
  search.selecting = false;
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
        // 结果头：左格是全选框，与每行的勾选框对齐；有勾选时计数与排序原位换成选择栏，高度不变。
        h('div', { class: 'results-head', id: 'results-head' },
          h('div', { class: 'head-pick' }, search.group.master),
          h('div', { class: 'head-main' },
            h('span', { id: 'results-count' }),
            h('div', { class: 'select-bar', id: 'select-bar', hidden: true }),
            sort,
            h('button', { class: 'link-btn select-toggle', id: 'select-toggle', type: 'button', onclick: toggleSelecting }, t('选择')))),
        h('div', { class: 'select-all-note', id: 'select-all-note', hidden: true }),
        h('ul', { class: 'results', id: 'results', role: 'listbox', 'aria-label': t('搜索结果') }),
      ),
      h('section', { class: 'pane detail-pane', id: 'detail', 'aria-label': t('会话详情') },
        h('div', { class: 'empty', text: DETAIL_HINT })),
    ),
  );
  // 先记下地址中要打开的会话：首屏没有结果时(例如它在回收区、普通列表已空)runSearch 会清掉选择，
  // 带 s 参数时保留，之后按 ID 单独打开详情。
  const sel = search.selected;
  await runSearch(true, Boolean(sel));
  input.focus();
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

/** 当前搜索条件的查询参数(不含分页)；搜索与“选择全部符合条件的”共用。 */
function searchParams() {
  const params = new URLSearchParams({ q: search.q });
  if (search.agents.size) params.set('agents', [...search.agents].join(','));
  if (search.cwd) params.set('cwd', search.cwd);
  if (search.days) params.set('days', search.days);
  if (search.subagents) params.set('subagents', 'true');
  if (search.sort) params.set('sort', search.sort);
  return params;
}

/**
 * 搜索并刷新结果列表；reset 为 true 时从第一页重新取。keepDetail 为 true 时，没有结果也不清掉右侧正在看的会话。
 * 换关键词或筛选条件时清空已选；keepPicked 为 true(改排序、保存别名、批量操作后刷新)时保留。
 */
async function runSearch(reset, keepDetail = false, keepPicked = false) {
  if (!reset && search.loadingFirst) return;
  const seq = ++search.seq;
  const offset = reset ? 0 : search.items.length;
  if (reset && !keepPicked) {
    search.picked.clear();
    search.rowErrors.clear();
    search.group?.clear();
  }
  if (reset) {
    // 立即清空旧列表，旧列表上的“加载更多”随之消失。
    search.loadingFirst = true;
    search.items = [];
    search.total = 0;
    syncFilterUI();
    syncHash();
    renderResults();
  }
  const params = searchParams();
  params.set('offset', String(offset));
  params.set('limit', '50');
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
  // 已选会话以最新的结果为准(例如批量移入失败后，会话的指纹已更新)。
  for (const it of page.items) {
    if (search.picked.has(key(it.meta))) search.picked.set(key(it.meta), { meta: it.meta, status: it.status, fingerprint: it.fingerprint, alias: it.alias });
  }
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
  list.classList.toggle('selecting', search.selecting);
  if (search.loadingFirst) {
    head.textContent = t('正在搜索…');
    list.replaceChildren();
    search.group.setKeys([]);
    renderSelectBar();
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
    const title = it.alias || m.title || t('未命名会话');
    // 行内勾选框不单独占 Tab 停靠点：焦点在行上时按空格勾选。
    const pick = search.group.box(key(m), t('选中“{title}”', { title: clip(title, 60) }));
    pick.tabIndex = -1;
    const failed = search.rowErrors.get(key(m));
    const li = h('li', {
      class: 'result', role: 'option', tabindex: '-1', 'aria-selected': String(search.selected === key(m)), 'data-index': i,
    },
      h('time', { class: 'result-date', datetime: updated?.toISOString(), title: fullTime },
        pick,
        h('span', { class: 'sr-only', text: fullTime }),
        h('span', { class: 'date-scale', 'aria-hidden': 'true' },
          yearLabel ? h('span', { class: 'date-year', text: yearLabel }) : null,
          dateLabel ? h('span', { class: 'date-day', text: dateLabel }) : null,
          h('span', { class: 'date-hour', text: timeLabel }),
        ),
      ),
      h('div', { class: 'result-copy' },
        h('div', { class: 'title', text: title }),
        h('div', { class: 'meta' },
          failed ? h('span', { class: 'badge warn', title: failed, text: t('未完成') }) : null,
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
      // 空格勾选，Shift + 空格按范围勾选；⌘A 勾选已列出的全部；Esc 取消选择。
      if (e.key === ' ') { e.preventDefault(); search.group.toggle(key(m), e.shiftKey); }
      if (e.key === 'a' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); search.group.set(search.items.map((x) => key(x.meta)), true); }
      if (e.key === 'Escape' && search.group.picked.size) { e.preventDefault(); search.group.clear(); }
    });
    return li;
  }));
  search.group.setKeys(search.items.map((it) => key(it.meta)));
  renderSelectBar();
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

/** 勾选变化后：补齐已选会话的数据(取自已列出的结果)，去掉取消勾选的，再刷新选择栏。 */
function onPicked() {
  for (const k of search.group.picked) {
    if (search.picked.has(k)) continue;
    const it = search.items.find((x) => key(x.meta) === k);
    if (it) search.picked.set(k, { meta: it.meta, status: it.status, fingerprint: it.fingerprint, alias: it.alias });
  }
  for (const k of [...search.picked.keys()]) if (!search.group.picked.has(k)) search.picked.delete(k);
  renderSelectBar();
}

/** 已选会话的数据，供批量操作使用；只取界面上仍勾选的会话。 */
function pickedItems() {
  return [...search.group.picked].map((k) => search.picked.get(k)).filter(Boolean);
}

/**
 * 还原成功后调用：还原接口返回前已把会话改回可搜索状态，并为对应 agent 排队同步。
 * 发起时的会话页仍在(epoch 为发起时的 routeSeq)时按当前条件重新查询，让还原的会话回到列表中。
 */
function afterRestore(epoch) {
  refreshSync();
  if (epoch === routeSeq && document.getElementById('results')) runSearch(true, true, true);
  // 移入后切到了回收区再点“撤销”：刷新正在查看的回收区，去掉已还原的条目。
  if (trashView?.epoch === routeSeq && document.querySelector('.trash-results')) trashView.reload().catch((e) => toast(e.message, true));
}

/** 窄屏(600px 及以下)切换勾选模式；退出时取消选择。 */
function toggleSelecting() {
  search.selecting = !search.selecting;
  if (!search.selecting) search.group.clear();
  renderResults();
}

/** 按当前条件选中全部符合条件的会话(最多 MATCHING_LIMIT 个，按最后更新倒序)。取回前条件已改变时放弃。 */
async function pickAllMatching() {
  const seq = search.seq;
  try {
    const r = await api(`/api/sessions/matching?${searchParams()}`);
    if (seq !== search.seq) return;
    // 以接口结果为本次的完整选择：超过上限时接口按最后更新取前 1000 个，先前勾选的其他会话一并取消。
    search.group.clear();
    for (const it of r.items) search.picked.set(key(it.session), { meta: it.session, status: it.status, fingerprint: it.fingerprint, alias: it.alias });
    search.group.set(r.items.map((it) => key(it.session)), true);
  } catch (e) {
    toast(e.message, true);
  }
}

/** 复制已选会话的 ID，每行一个。 */
function copyPickedIds() {
  const ids = pickedItems().map((p) => p.meta.native_id);
  copyText(ids.join('\n')).then(() => toast(t('已复制 {n} 个会话 ID', { n: ids.length })), () => toast(t('复制失败，请手动选择文字复制'), true));
}

/**
 * 把已选会话移入回收区：不能删除的 agent 跳过；确认框按 agent、两级删除和可能仍在运行分别说明。
 * 移走的从列表中去掉，失败的保持勾选并在行内显示原因；提示中可以撤销(批量还原这次移入成功的)。
 */
async function batchTrash() {
  const all = pickedItems();
  const items = all.filter((p) => AGENT_SPECS[p.meta.agent]?.deletable);
  const skipped = all.filter((p) => !AGENT_SPECS[p.meta.agent]?.deletable);
  if (!items.length) {
    toast(t('选中的会话都不能在本工具中删除'), true);
    return;
  }
  const perAgent = {};
  items.forEach((p) => (perAgent[p.meta.agent] = (perAgent[p.meta.agent] ?? 0) + 1));
  const agents = Object.entries(perAgent).map(([a, n]) => t('{agent} {n} 个', { agent: AGENTS[a], n })).join(t('、'));
  const missing = items.filter((p) => p.status === 'missing').length;
  const recent = items.filter((p) => p.meta.updated_at && Date.now() - p.meta.updated_at < RECENT_MS).length;
  const lines = [t('将把选中的 {n} 个会话移入回收区：{agents}。可以在回收区还原。', { n: items.length, agents })];
  if (items.length - missing) lines.push(t('{n} 个将在彻底删除时从 agent 中删除原始会话，本工具保留对话文字', { n: items.length - missing }));
  if (missing) lines.push(t('{n} 个原始会话已不存在，彻底删除时删除本工具中保留的记录', { n: missing }));
  if (skipped.length) {
    const names = [...new Set(skipped.map((p) => AGENTS[p.meta.agent]))].join(t('、'));
    lines.push(t('{n} 个 {names} 会话不能在本工具中删除，将跳过', { n: skipped.length, names }));
  }
  if (recent) lines.push({ text: t('其中 {n} 个会话最近 5 分钟内有更新，可能仍在运行。', { n: recent }), warn: true });
  if (!(await confirmDialog(t('批量移入回收区'), lines, t('移入回收区'), true))) return;
  // 会话页每次进入都会新建勾选组件：返回时组件已变说明页面已切换，只提示结果，不改动当时的页面和地址。
  const group = search.group;
  const epoch = routeSeq;
  const stillHere = () => epoch === routeSeq && search.group === group && document.getElementById('results');
  // 分批提交，选择栏显示进度并可停止；期间列表不可操作。
  const progress = batchProgress(t('正在移入回收区'), items.length);
  const listEl = document.getElementById('results');
  search.busy = true;
  listEl.inert = true;
  listEl.classList.add('busy');
  document.getElementById('select-bar').replaceChildren(progress.el);
  const run = await runInChunks(
    items.map((p) => ({ agent: p.meta.agent, native_id: p.meta.native_id, fingerprint: p.fingerprint })),
    (chunk) => api('/api/cleanup/apply', { method: 'POST', body: { items: chunk } }),
    progress.update,
    progress.stopped,
  );
  search.busy = false;
  listEl.inert = false;
  listEl.classList.remove('busy');
  if (run.error && !run.results.length) {
    toast(run.error.message, true);
    renderSelectBar();
    return;
  }
  const res = run.results;
  const done = res.filter((r) => !r.error);
  const failed = res.filter((r) => r.error);
  const moved = new Set(done.map((r) => `${r.agent}/${r.native_id}`));
  const entries = done.map((r) => r.entry);
  const base = failed.length
    ? t('已移入 {done} 个，{failed} 个失败：{error}', { done: done.length, failed: failed.length, error: failed[0].error })
    : t('已移入 {n} 个会话', { n: done.length });
  const note = interruptNote(run, items.length);
  const message = note ? `${base}${t('；')}${note}` : base;
  const undo = entries.length ? {
    label: t('撤销'),
    run: async () => {
      try {
        const undoEpoch = routeSeq;
        const r = await api('/api/trash/batch', { method: 'POST', body: { action: 'restore', entries } });
        const bad = r.filter((x) => x.error);
        toast(bad.length
          ? t('已还原 {done} 个，{failed} 个失败：{error}', { done: r.length - bad.length, failed: bad.length, error: bad[0].error })
          : t('已还原 {n} 个会话', { n: r.length }), bad.length > 0);
        if (r.length > bad.length) afterRestore(undoEpoch);
      } catch (e) {
        toast(e.message, true);
      }
    },
  } : null;
  if (!stillHere()) {
    toast(message, failed.length > 0 || Boolean(run.error), undo);
    renderSelectBar();
    return;
  }
  search.rowErrors.clear();
  failed.forEach((r) => search.rowErrors.set(`${r.agent}/${r.native_id}`, r.error));
  search.group.set([...moved], false);
  if (search.selected && moved.has(search.selected)) clearDetail(t('会话已移入回收区，可以在“回收区”页还原。'));
  // 按当前条件重新查询，列表与总数以服务端为准；保留失败项的勾选，并换成最新数据(再次提交时用新的指纹)。
  await runSearch(true, true, true);
  const listed = new Set(search.items.map((it) => key(it.meta)));
  await Promise.all(failed.map(async (r) => {
    const k = `${r.agent}/${r.native_id}`;
    if (listed.has(k) || !search.group.picked.has(k)) return;
    try {
      const d = await api(`/api/sessions/${r.agent}/${encodeURIComponent(r.native_id)}`);
      // 读取期间可能已换条件或取消勾选：只更新仍勾选的会话。
      if (stillHere() && search.group.picked.has(k)) search.picked.set(k, { meta: d.session, status: d.status, fingerprint: d.fingerprint, alias: d.alias });
    } catch {
      // 读取失败时保留原数据，再次提交会得到同样的说明。
    }
  }));
  toast(message, failed.length > 0 || Boolean(run.error), undo);
}

/**
 * 结果头：没有勾选时显示计数与排序；有勾选时原位换成选择栏(已选数量与批量操作)。
 * 已列出的全部勾选且还有没列出的时，结果头下方提示可以选择全部符合条件的。
 */
function renderSelectBar() {
  const bar = document.getElementById('select-bar');
  // 批量操作进行中，选择栏显示的是进度，不重绘。
  if (!bar || search.busy) return;
  const n = search.group.picked.size;
  document.getElementById('results-head').classList.toggle('picking', n > 0);
  document.getElementById('results-head').classList.toggle('selecting', search.selecting);
  document.getElementById('results-count').hidden = n > 0;
  document.getElementById('results-sort').hidden = n > 0 || searchTerms().length === 0;
  document.getElementById('select-toggle').textContent = search.selecting ? t('完成') : t('选择');
  bar.hidden = n === 0;
  bar.replaceChildren(...(n ? [
    h('span', { class: 'picked-count', text: t('已选 {n} 个', { n }) }),
    h('span', { class: 'bar-actions' },
      exportMenu(() => pickedItems().map(({ meta }) => ({ agent: meta.agent, native_id: meta.native_id }))),
      h('button', { class: 'btn sm', type: 'button', onclick: copyPickedIds }, t('复制会话 ID')),
      h('button', { class: 'btn sm danger', type: 'button', onclick: batchTrash }, t('移入回收区')),
      iconButton(t('取消选择'), 'close', () => search.group.clear())),
  ] : []));

  const note = document.getElementById('select-all-note');
  const listed = search.items.map((it) => key(it.meta));
  const allListed = listed.length > 0 && listed.every((k) => search.group.picked.has(k));
  if (!allListed || search.total <= listed.length) {
    note.hidden = true;
    return;
  }
  const cap = Math.min(search.total, MATCHING_LIMIT);
  note.hidden = false;
  note.replaceChildren(...(n >= cap
    ? [search.total > MATCHING_LIMIT ? t('已选按最后更新的前 {n} 个会话。', { n }) : t('已选全部符合条件的 {n} 个会话。', { n }),
       h('button', { class: 'link-btn', type: 'button', onclick: () => search.group.clear() }, t('取消选择'))]
    : [t('已选列出的 {n} 个。', { n: listed.length }),
       h('button', { class: 'link-btn', type: 'button', onclick: pickAllMatching },
         search.total > MATCHING_LIMIT ? t('选择前 {n} 个', { n: MATCHING_LIMIT }) : t('选择全部符合条件的 {n} 个', { n: search.total }))]));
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
      class: 'btn danger push', disabled: !d.deletable || d.status === 'trashed',
      title: d.deletable ? null : t('{agent} 会话请在 {agent} 中删除', { agent: AGENTS[m.agent] }),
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
          runSearch(true, true, true);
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
    d.status === 'trashed' ? h('p', { class: 'notice' }, t('这个会话在回收区中。'), ' ',
      h('button', { class: 'link-btn', type: 'button', onclick: (e) => restoreFromDetail(m, e.currentTarget) }, t('还原'))) : null,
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

/** 从详情还原回收区中的会话：按 agent 与会话 ID 找到回收区条目后还原，再重新打开详情。 */
async function restoreFromDetail(m, btn) {
  const epoch = routeSeq;
  btn.disabled = true;
  try {
    const entry = (await api('/api/trash')).find((it) => it.agent === m.agent && it.native_id === m.native_id);
    if (!entry) throw new Error(t('回收区中找不到这个会话'));
    await api(`/api/trash/${encodeURIComponent(entry.id)}/restore`, { method: 'POST', body: {} });
    toast(t('已还原'));
    afterRestore(epoch);
    // 还原期间已切到别的会话或页面时只提示结果。
    if (epoch === routeSeq && btn.isConnected) openDetail(m.agent, m.native_id);
  } catch (e) {
    toast(e.message, true);
    btn.disabled = false;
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
    if (search.group?.picked.has(key(m))) search.group.set([key(m)], false);
    renderResults();
    clearDetail(t('会话已移入回收区，可以在“回收区”页还原。'));
    toast(t('已移入回收区'), false, {
      label: t('撤销'),
      run: async () => {
        try {
          const undoEpoch = routeSeq;
          await api(`/api/trash/${encodeURIComponent(r.entry)}/restore`, { method: 'POST', body: {} });
          toast(t('已还原'));
          afterRestore(undoEpoch);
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
  // 关键词规则同会话搜索：匹配标题、别名和对话内容，多个关键词用空格分隔。
  const kw = h('input', { type: 'text', placeholder: t('标题或对话内容包含，多个关键词用空格分隔'), 'aria-label': t('关键词') });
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
    q: kw.value.trim() || null,
  });

  const runPreview = async () => {
    const body = conditions();
    try {
      const r = await api('/api/cleanup/preview', { method: 'POST', body });
      r.missingOnly = body.missing_only;
      const conditioned = body.agents.length > 0 || body.empty_only || body.subagents_only || body.before !== null || body.cwd !== null || body.q !== null;
      renderPreview(r, conditioned);
    } catch (e) {
      toast(e.message, true);
    }
  };

  const renderPreview = (r, conditioned) => {
    const count = h('span', { class: 'hint' });
    const apply = h('button', { class: 'btn primary danger' });
    const applyBar = h('div', { class: 'apply-bar' }, count, apply);
    const sync = () => {
      const n = group.picked.size;
      apply.disabled = n === 0;
      apply.textContent = n ? t('将选中的 {n} 个移入回收区', { n }) : t('移入回收区');
      count.textContent = t('已选 {n} 个，共列出 {total} 个', { n, total: rows.length });
    };
    const group = checkGroup(sync);
    const rows = r.items.map((it) => ({
      it, box: group.box(key(it.session), t('选中“{title}”', { title: clip(it.session.title || t('未命名会话'), 60) })),
    }));
    group.setKeys(r.items.map((it) => key(it.session)));
    // 没设任何条件时列出的是全部可清理的会话，默认都不勾选，避免一次确认就移走全部。
    if (conditioned) group.set(r.items.map((it) => key(it.session)), true);
    apply.addEventListener('click', async () => {
      const chosen = r.items.filter((it) => group.picked.has(key(it.session)));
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
      // 分批提交，操作栏显示进度并可停止；期间预览表格不可操作。
      const progress = batchProgress(t('正在移入回收区'), chosen.length);
      applyBar.replaceChildren(progress.el);
      // 只冻结表格，进度里的“停止”按钮仍可点击。
      const table = preview.querySelector('table');
      if (table) table.inert = true;
      const run = await runInChunks(
        chosen.map((it) => ({ agent: it.session.agent, native_id: it.session.native_id, fingerprint: it.fingerprint })),
        (chunk) => api('/api/cleanup/apply', { method: 'POST', body: { items: chunk } }),
        progress.update,
        progress.stopped,
      );
      const res = run.results;
      const failed = res.filter((x) => x.error);
      const base = failed.length
        ? t('已移入 {done} 个，{failed} 个失败：{error}', { done: res.length - failed.length, failed: failed.length, error: failed[0].error })
        : t('已移入 {n} 个会话', { n: res.length });
      const note = interruptNote(run, chosen.length);
      toast(run.error && !res.length ? run.error.message : note ? `${base}${t('；')}${note}` : base, failed.length > 0 || Boolean(run.error));
      runPreview();
    });
    sync();

    preview = h('div', { class: 'preview' },
      h('p', { class: 'lead', text: r.total > r.items.length ? t('符合条件的有 {total} 个会话，下面列出最早的 {n} 个。', { total: r.total, n: r.items.length }) : t('符合条件的有 {total} 个会话。', { total: r.total }) }),
      conditioned || !r.items.length ? null : h('p', { class: 'notice', text: t('没有设置任何条件，下面列出的是全部可清理的会话，默认都不勾选。') }),
      r.items.length ? h('table', { class: 'plain cleanup-table' },
        h('thead', {}, h('tr', {}, h('th', { class: 'check-cell' }, group.master), h('th', { text: t('会话') }), h('th', { text: 'Agent' }), h('th', { text: t('最后更新') }), h('th', { text: t('记录数') }))),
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
      r.items.length ? applyBar : null,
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
    h('div', { class: 'field' }, h('span', { text: t('关键词') }), kw),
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

// 当前回收区页的 { epoch, reload }；页面已切换时 epoch 与 routeSeq 不同。
let trashView = null;

/**
 * 回收区页：搜索(标题、别名、对话内容、会话 ID)、按 agent 与状态筛选、排序；表格中逐条操作，
 * 勾选后在底部操作栏批量还原、彻底删除、重试或导出。批量与单条操作都走 POST /api/trash/batch。
 */
async function trashPage(main) {
  let entries = await api('/api/trash');
  // q 为关键词，hits 为全文搜索命中的会话(键为 agent/native_id，值为摘要)，没有关键词时为 null；
  // errors 为上次操作失败的原因(键为条目 ID)。
  // pending 为关键词已改、对应的查询还没完成：期间旧结果变灰且不可操作，排序、筛选重绘也保持不变。
  const view = { q: '', agents: new Set(), state: '', sort: 'trashed', hits: null, seq: 0, pending: false, errors: new Map() };
  // 批量操作进行中：操作栏显示进度，表格和“清空回收区”不可操作。
  let busy = false;
  const stateText = { trashed: t('在回收区'), needs_attention: t('需要处理') };
  // 清单没有源步骤，说明移入时原始会话已不存在，彻底删除的是本工具中保留的记录(第二级)。
  const indexOnly = (item) => !item.steps.length;
  const ekey = (item) => `${item.agent}/${item.native_id}`;
  const results = h('div', { class: 'trash-results' });
  const bar = h('div', { class: 'apply-bar', hidden: true });
  const group = checkGroup(() => renderBar());

  const input = h('input', {
    type: 'search', placeholder: t('搜索回收区中的标题、对话内容或会话 ID'), 'aria-label': t('搜索回收区'), autocomplete: 'off',
  });
  const chips = h('div', { class: 'chips', role: 'group', 'aria-label': t('按 agent 筛选') });
  const stateSel = h('select', { 'aria-label': t('状态') },
    ...[['', t('全部状态')], ['trashed', t('在回收区')], ['needs_attention', t('需要处理')]].map(([v, label]) => h('option', { value: v }, label)));
  const sortSel = h('select', { 'aria-label': t('排序方式') },
    ...[['trashed', t('按移入时间')], ['updated', t('按最后更新')]].map(([v, label]) => h('option', { value: v }, label)));
  const clearAll = h('button', { class: 'btn danger push', type: 'button', onclick: () => clearTrash() }, t('清空回收区'));

  // 条件改变时清空已选，避免看不见的条目被一起处理。
  const changed = () => {
    group.clear();
    render();
  };

  /** 有关键词时按页取回回收区中全文命中的全部会话；取回前关键词又变了就放弃。 */
  const runQuery = async () => {
    const seq = ++view.seq;
    if (!view.q.trim()) {
      view.hits = null;
      view.pending = false;
      changed();
      return;
    }
    const hits = new Map();
    try {
      for (let offset = 0; ; offset += 200) {
        const params = new URLSearchParams({ q: view.q, status: 'trashed', subagents: 'true', offset: String(offset), limit: '200' });
        const page = await api(`/api/sessions?${params}`);
        if (seq !== view.seq) return;
        page.items.forEach((it) => hits.set(key(it.meta), it.snippet));
        if (offset + 200 >= page.total) break;
      }
    } catch (e) {
      // 全文查询失败时只按标题、别名、工作目录和会话 ID 在页面内匹配，并提示原因。
      if (seq !== view.seq) return;
      toast(e.message, true);
      view.hits = null;
      view.pending = false;
      changed();
      return;
    }
    view.hits = hits;
    view.pending = false;
    changed();
  };
  let debounce;
  input.addEventListener('input', () => {
    // 关键词一改就清空勾选，并立即让旧结果变灰、不可操作，直到这个关键词的查询完成(之后由 render 按 pending 维持)。
    view.pending = true;
    // 立即让在途的查询失效：它若在下面的防抖期间返回，不能写回旧结果、提前解冻。
    view.seq += 1;
    results.inert = true;
    results.classList.add('stale');
    group.clear();
    clearTimeout(debounce);
    debounce = setTimeout(() => { view.q = input.value; runQuery(); }, 250);
  });
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && input.value) { e.preventDefault(); input.value = ''; view.q = ''; runQuery(); }
  });
  stateSel.addEventListener('change', () => { view.state = stateSel.value; changed(); });
  sortSel.addEventListener('change', () => { view.sort = sortSel.value; render(); });

  /** 当前条件下列出的条目：需要处理的固定在最前，其余按所选时间倒序。 */
  const visible = () => {
    const q = view.q.trim().toLowerCase();
    const time = (it) => (view.sort === 'updated' ? it.updated_at : it.trashed_at) ?? 0;
    return entries
      .filter((it) => (!view.agents.size || view.agents.has(it.agent)) && (!view.state || it.state === view.state)
        && (!q || view.hits?.has(ekey(it)) || [it.title, it.alias, it.cwd, it.native_id].some((v) => v?.toLowerCase().includes(q))))
      .sort((a, b) => (b.state === 'needs_attention') - (a.state === 'needs_attention') || time(b) - time(a));
  };

  /** agent 筛选按键：只列回收区中有的 agent，带个数。 */
  const renderChips = () => {
    const counts = {};
    entries.forEach((it) => (counts[it.agent] = (counts[it.agent] ?? 0) + 1));
    chips.replaceChildren(...Object.keys(AGENTS).filter((a) => counts[a]).map((a) => h('button', {
      class: 'chip', type: 'button', 'aria-pressed': String(view.agents.has(a)),
      onclick: () => {
        view.agents.has(a) ? view.agents.delete(a) : view.agents.add(a);
        renderChips();
        changed();
      },
    }, agentIcon(a), AGENTS[a], h('span', { class: 'count', text: counts[a] }))));
  };

  const clearFilters = () => {
    view.agents.clear();
    view.state = '';
    stateSel.value = '';
    input.value = '';
    view.q = '';
    renderChips();
    runQuery();
  };

  const rowActions = (item) => (item.state === 'trashed'
    ? [h('button', { class: 'btn sm', type: 'button', onclick: () => runBatch('restore', [item]) }, t('还原')),
       h('button', { class: 'btn sm danger', type: 'button', onclick: () => purge([item]) }, t('彻底删除'))]
    : [h('button', { class: 'btn sm', type: 'button', onclick: () => runBatch('retry', [item]) }, t('重试'))]);

  const row = (item) => {
    const title = item.alias || item.title || t('未命名会话');
    const snippet = view.hits?.get(ekey(item));
    const error = view.errors.get(item.id) || item.error;
    return h('tr', {},
      h('td', { class: 'check-cell' }, group.box(item.id, t('选中“{title}”', { title: clip(title, 60) }))),
      h('td', {},
        h('div', { class: 'trash-title' },
          item.state === 'needs_attention' ? h('span', { class: 'badge warn', text: stateText.needs_attention }) : null,
          // 在新标签页打开会话，不打断这里的筛选和勾选。
          h('a', { class: 'clamp-2', href: `#/sessions?s=${encodeURIComponent(ekey(item))}`, target: '_blank', rel: 'noopener', text: title })),
        item.cwd ? h('div', { class: 'hint mono clamp-1', title: item.cwd, text: item.cwd }) : null,
        snippet ? snippetNode(snippet) : null,
        h('div', { class: 'hint', text: indexOnly(item) ? t('原始会话已不存在，彻底删除时删除本工具中的记录') : t('彻底删除时删除原始会话，本工具保留对话文字') }),
        error ? h('div', { class: 'error', text: error }) : null),
      h('td', { class: 'nowrap' }, agentIcon(item.agent), ' ', AGENTS[item.agent]),
      h('td', { class: 'nowrap', title: fmtTime(item.trashed_at), text: fmtTime(item.trashed_at) }),
      h('td', { class: 'nowrap', text: item.message_count == null ? '-' : t('{n} 条记录', { n: item.message_count }) }),
      h('td', { class: 'nowrap row-actions' }, ...rowActions(item)));
  };

  const render = () => {
    const list = visible();
    results.inert = view.pending || busy;
    results.classList.toggle('stale', view.pending || busy);
    clearAll.disabled = busy || !entries.some((it) => it.state === 'trashed');
    group.setKeys(list.map((it) => it.id));
    if (!entries.length) {
      results.replaceChildren(h('div', { class: 'empty', text: t('回收区是空的。') }));
    } else if (!list.length) {
      results.replaceChildren(h('div', { class: 'empty' },
        h('p', { text: t('没有符合条件的会话。') }), h('button', { class: 'btn', type: 'button', onclick: clearFilters }, t('清除筛选'))));
    } else {
      results.replaceChildren(h('table', { class: 'plain cleanup-table trash-table' },
        h('thead', {}, h('tr', {},
          h('th', { class: 'check-cell' }, group.master), h('th', { text: t('会话') }), h('th', { text: 'Agent' }),
          h('th', { text: t('移入时间') }), h('th', { text: t('记录数') }), h('th', { class: 'row-actions', text: t('操作') }))),
        h('tbody', {}, ...list.map(row))));
    }
    renderBar();
  };

  /** 底部操作栏：已选数量与可做的批量操作；选中项含需要处理的条目时，还原、彻底删除只处理在回收区的。 */
  const renderBar = () => {
    // 批量操作进行中操作栏显示进度，不重绘。
    if (busy) return;
    // 查询未完成时旧结果不可操作，操作栏也不显示。
    const picked = view.pending ? [] : entries.filter((it) => group.picked.has(it.id));
    bar.hidden = !picked.length;
    if (!picked.length) {
      bar.replaceChildren();
      return;
    }
    const trashed = picked.filter((it) => it.state === 'trashed');
    const attention = picked.filter((it) => it.state === 'needs_attention');
    // replaceChildren 会把 null 当成文字“null”，先去掉不显示的按钮。
    bar.replaceChildren(...[
      h('span', { class: 'hint', text: t('已选 {n} 个', { n: picked.length }) }),
      attention.length ? h('button', { class: 'btn', type: 'button', onclick: () => runBatch('retry', attention) }, t('重试')) : null,
      trashed.length ? h('button', { class: 'btn', type: 'button', onclick: () => runBatch('restore', trashed) }, t('还原')) : null,
      exportMenu(() => picked.map((it) => ({ agent: it.agent, native_id: it.native_id })), 'btn'),
      trashed.length ? h('button', { class: 'btn primary danger', type: 'button', onclick: () => purge(picked) }, t('彻底删除')) : null,
      iconButton(t('取消选择'), 'close', () => group.clear()),
    ].filter(Boolean));
  };

  /** 重新读取回收区并保留指定条目的勾选(批量操作中失败的)。 */
  const reload = async (keep = []) => {
    entries = await api('/api/trash');
    group.clear();
    // 只恢复当前筛选下仍列出的条目的勾选(例如失败后变为“需要处理”、被状态筛选隐藏的不再勾选)。
    // 新关键词的查询未完成时不恢复(当前列出的仍是旧结果)。
    const ids = new Set(visible().map((it) => it.id));
    const still = view.pending ? [] : keep.filter((id) => ids.has(id));
    if (still.length) group.set(still, true);
    renderChips();
    render();
  };

  /** 对条目执行还原、彻底删除或重试；结束后提示成功与失败个数，失败原因显示在对应行，失败的保持勾选。 */
  const runBatch = async (action, list) => {
    // 分批提交，操作栏显示进度并可停止(Codex 会话每个约 1 秒，几百个要几分钟)。
    const label = { restore: t('正在还原'), purge: t('正在彻底删除'), retry: t('正在重试') }[action];
    const progress = batchProgress(label, list.length);
    busy = true;
    results.inert = true;
    results.classList.add('stale');
    clearAll.disabled = true;
    bar.hidden = false;
    bar.replaceChildren(progress.el);
    const run = await runInChunks(
      list.map((it) => it.id),
      (chunk) => api('/api/trash/batch', { method: 'POST', body: { action, entries: chunk } }),
      progress.update,
      progress.stopped,
    );
    busy = false;
    if (run.error && !run.results.length) {
      toast(run.error.message, true);
      await reload();
      return;
    }
    const res = run.results;
    const failed = res.filter((r) => r.error);
    const done = res.length - failed.length;
    view.errors = new Map(failed.map((r) => [r.entry, r.error]));
    let message;
    if (failed.length) {
      message = t('{done} 个成功，{failed} 个失败：{error}', { done, failed: failed.length, error: failed[0].error });
    } else if (action === 'restore') {
      message = done === 1 ? t('已还原') : t('已还原 {n} 个会话', { n: done });
    } else if (action === 'purge') {
      message = done === 1 ? t('已彻底删除') : t('已彻底删除 {n} 个会话', { n: done });
    } else {
      message = done === 1 ? t('已重试') : t('已重试 {n} 个', { n: done });
    }
    const note = interruptNote(run, list.length);
    toast(note ? `${message}${t('；')}${note}` : message, failed.length > 0 || Boolean(run.error));
    if (action === 'restore' && done) refreshSync();
    await reload(failed.map((r) => r.entry));
  };

  /** 彻底删除前确认：单个时说明这一个的后果；多个时按两级删除分别计数。需要处理的条目不处理。 */
  const purge = async (list) => {
    const items = list.filter((it) => it.state === 'trashed');
    let lines;
    if (items.length === 1 && list.length === 1) {
      const [item] = items;
      const title = t('“{title}”', { title: clip(item.alias || item.title || t('未命名会话'), 80) });
      lines = [indexOnly(item)
        ? t('将永久删除本工具中保留的{title}的对话文字，删除后无法再搜索和查看。', { title })
        : t('将从 {agent} 中永久删除{title}的原始会话，无法还原。本工具仍保留对话文字，可以搜索和查看，但不能再恢复这个会话。', { agent: AGENTS[item.agent], title })];
    } else {
      const records = items.filter(indexOnly).length;
      const parts = [
        items.length - records ? t('{n} 个从 agent 中删除原始会话，本工具保留对话文字', { n: items.length - records }) : '',
        records ? t('{n} 个删除本工具中保留的记录', { n: records }) : '',
      ].filter(Boolean).join(t('；'));
      lines = [t('选中的 {n} 个会话将被彻底删除，无法还原：{parts}。', { n: items.length, parts })];
      if (list.length > items.length) lines.push(t('{n} 个需要处理的条目不会处理。', { n: list.length - items.length }));
    }
    if (!(await confirmDialog(t('彻底删除'), lines, t('彻底删除'), true))) return;
    await runBatch('purge', items);
  };

  const clearTrash = async () => {
    const trashed = entries.filter((item) => item.state === 'trashed');
    const records = trashed.filter(indexOnly).length;
    const parts = [
      trashed.length - records ? t('{n} 个从 agent 中删除原始会话，本工具保留对话文字', { n: trashed.length - records }) : '',
      records ? t('{n} 个删除本工具中保留的记录', { n: records }) : '',
    ].filter(Boolean).join(t('；'));
    if (!(await confirmDialog(t('清空回收区'), [t('回收区中的 {n} 个会话将被彻底删除，无法还原：{parts}。需要处理的条目会保留。', { n: trashed.length, parts })], t('清空回收区'), true))) return;
    // 与批量彻底删除相同：分批提交并显示进度，可以中途停止。
    group.clear();
    await runBatch('purge', trashed);
  };

  // 登记当前回收区页，会话页移入后的“撤销”在这里成功时据此刷新(页面已切换则不刷新)。
  trashView = { epoch: routeSeq, reload: () => reload() };
  renderChips();
  render();
  main.replaceChildren(h('div', { class: 'page' },
    h('h1', { text: t('回收区') }),
    h('p', { class: 'lead', text: t('移入回收区的会话可以还原到原位置。彻底删除分两级：原始会话还在的，删除 agent 中的原始会话，本工具仍保留对话文字，可以搜索和查看；原始会话已不存在的，删除本工具中保留的记录。彻底删除后无法还原。') }),
    h('section', { class: 'searchbar trash-bar' },
      h('div', { class: 'search-field' }, input),
      h('div', { class: 'filters' }, chips, stateSel, sortSel, clearAll)),
    results,
    bar,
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
      desc: t('搜索会话。有关键词时默认按相关度排序：命中位置为主(标题或别名 > 首条提问 > 你的输入 > AI 回复 > 其他内容)，最近更新的会话适当靠前；没有关键词时按最后更新时间倒序。返回 `{ total, items }`，items 中每条为 `{ meta, alias, status, snippet, match, fingerprint }`：meta 为会话信息；alias 为本工具中的别名，没有时为 `null`，显示时优先于 meta.title；status 为 `active`(原始会话存在)或 `missing`(原始会话已不存在，只能查看)；snippet 为命中摘要 `{ text, highlights }`，highlights 是按字符计的 `[起, 止)` 区间；match 为最好的命中位置：`title`、`first_prompt`、`user`、`assistant`、`other`，没有关键词时为 `null`；fingerprint 为会话指纹，批量移入回收区(`/api/cleanup/apply`)时作为确认依据。'),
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
      method: 'GET', path: '/api/sessions/matching',
      desc: t('参数同上，但 sort、offset、limit 不起作用：总是按最后更新倒序列出全部符合条件的会话，最多 1000 个，不含摘要。返回 `{ total, items }`，total 为符合条件的总数，items 中每条为 `{ session, status, fingerprint, alias }`，适合批量操作前取回全部会话的 ID 与指纹。'),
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
      method: 'POST', path: '/api/export', token: true,
      desc: t('把多个会话导出为一个 zip，每个会话一个文件。请求体 `{ "items": [{ "agent", "native_id" }], "format": "md" }`，format 为 `md`(默认)或 `json`，最多 1000 个；回收区中和原始会话已不存在的会话也能导出。条目为空或超过 1000 个、格式不对时返回 400，agent 取值不对时返回 422，会话不存在时返回 404。'),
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
    { method: 'POST', path: '/api/cleanup/preview', token: true, desc: t('按条件预览可清理的会话，最多 1000 条。请求体字段都可省略：`missing_only`(为 `true` 时只选原始会话已不存在、只在本工具中保留的会话，默认只选原始会话仍存在的)、`agents`、`empty_only`、`subagents_only`、`before`(只选这个毫秒时间之前更新的)、`cwd`、`q`(关键词，规则同搜索)。') },
    { method: 'POST', path: '/api/cleanup/apply', token: true, desc: t('把预览中的会话移入回收区。请求体 `{ "items": [{ "agent", "native_id", "fingerprint" }] }`，返回每条的结果。') },
    { method: 'GET', path: '/api/trash', desc: t('回收区中的条目；`steps` 为空表示移入时原始会话已不存在，彻底删除的是本工具中的记录。每条另有 `message_count`、`updated_at`、`alias`，会话已不在索引中时为 `null`。') },
    { method: 'POST', path: '/api/trash/batch', token: true, desc: t('批量还原、彻底删除或重试。请求体 `{ "action": "restore", "entries": ["条目 ID"] }`，action 为 `restore`、`purge` 或 `retry`；在后台逐条执行，返回 `[{ entry, error }]`，error 为 `null` 表示成功；还原后自动同步对应的 agent。entries 为空时返回 400，action 取值不对时返回 422。') },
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
      note(t('请求体和响应都是 JSON(导出除外)。出错时返回 `{ "error": "说明" }`：400 参数不对，403 令牌或来源不对，404 会话或 agent 不存在，409 当前状态不允许(例如原始会话已不存在)，500 内部错误。只有请求体无法解析(不是合法 JSON、缺少字段、有未知字段，或 agent、action 等取值不在可选范围内)时，由框架返回 400 或 422，响应正文是纯文本说明；其他参数校验错误仍返回上面的 JSON。带请求体的请求要带请求头 `Content-Type: application/json`，缺少时返回 415，响应正文同样是纯文本。')),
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
