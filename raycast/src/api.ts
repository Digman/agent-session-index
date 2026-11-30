/**
 * Agent Session Index(agent-session-index)本机服务的客户端：搜索会话、在终端中恢复或 fork 会话。
 * 不引用 @raycast/api，便于在 node:test 中直接测试。
 *
 * 接口约定(与服务网页“接口”页一致)：
 * - 搜索 `GET /api/sessions?q=&limit=` 不需要令牌；
 * - 写操作要带请求头 `X-Agent-Session-Index-Token`。令牌每次启动服务都会变，写在首页的
 *   `<meta name="agent-session-index-token">` 中；本机进程本来就能读到首页，所以直接从首页取，不需要额外开放接口。
 *   非浏览器请求不带 Origin，服务端放行；
 * - 首页 `<html lang>` 是服务界面当前使用的语言(`zh-CN` 或 `en`)，本扩展据此切换界面语言。
 */

import { Lang, t } from "./i18n";

export const DEFAULT_SERVICE_URL = "http://127.0.0.1:7788";
const LOCAL_HOSTS = new Set(["127.0.0.1", "localhost"]);
const localOnly = () => t("服务地址只能是本机地址，例如 http://127.0.0.1:7788");

/** agent 标识，例如 claude；新版服务可能有扩展不认识的 agent。 */
export type AgentId = string;

/** 扩展内置的五家名称与图标(assets/agent-<标识>.png)；连旧版服务、取不到登记表时用名称兜底。 */
export const AGENT_NAMES: Record<AgentId, string> = {
  claude: "Claude Code",
  codex: "Codex",
  opencode: "OpenCode",
  grok: "Grok Build",
  gemini: "Gemini CLI",
};

export interface SessionMeta {
  agent: AgentId;
  native_id: string;
  title: string;
  cwd: string | null;
  updated_at: number | null;
  message_count: number;
  archived: boolean;
}

export interface SearchItem {
  meta: SessionMeta;
  /** 在 Agent Session Index 中起的别名，没有时为 null；显示时优先于 meta.title。旧版服务没有这个字段。 */
  alias?: string | null;
  /** active：原始会话存在；missing：原始会话已不存在，不能恢复。 */
  status: string;
  snippet: { text: string; highlights: [number, number][] };
}

export interface SearchPage {
  items: SearchItem[];
  total: number;
}

/** 恢复接口的返回：launched 为 false 时 error 说明原因，command 可复制到终端执行(只能用一次)。 */
export interface LaunchResult {
  launched: boolean;
  command: string;
  error: string | null;
}

/**
 * 校验扩展设置中的服务地址并去掉末尾斜杠；留空时用默认地址。
 * 服务只监听本机并校验 Host，所以只接受 http://127.0.0.1 或 http://localhost，其他地址直接报错。
 */
export function normalizeServiceUrl(raw: string | undefined): string {
  const text = (raw ?? "").trim();
  if (!text) return DEFAULT_SERVICE_URL;
  let url: URL;
  try {
    url = new URL(text);
  } catch {
    throw new Error(localOnly());
  }
  if (url.protocol !== "http:" || !LOCAL_HOSTS.has(url.hostname)) throw new Error(localOnly());
  return `${url.protocol}//${url.host}`;
}

/** 从首页 HTML 中取出访问令牌，取不到时返回 null。 */
export function parseToken(html: string): string | null {
  return html.match(/<meta name="agent-session-index-token" content="([^"]+)"/)?.[1] ?? null;
}

/** 从首页 HTML 的 `<html lang>` 取出服务界面语言：`en` 为英文，其余为中文；没有该属性(旧版服务)时返回 null。 */
export function parseLang(html: string): Lang | null {
  const lang = html.match(/<html[^>]*\slang="([^"]*)"/)?.[1];
  if (lang === undefined) return null;
  return lang.toLowerCase().startsWith("en") ? "en" : "zh";
}

/** 搜索接口地址；查询为空时服务返回按最后更新排序的全部会话。 */
export function searchUrl(base: string, query: string, limit = 50): string {
  return `${base}/api/sessions?${new URLSearchParams({ q: query, limit: String(limit) })}`;
}

/** 在网页中打开某个会话的地址；带上搜索词时，网页会在对话中高亮并停在第一处命中。 */
export function webUrl(base: string, agent: string, nativeId: string, query: string): string {
  const params = new URLSearchParams();
  if (query) params.set("q", query);
  params.set("s", `${agent}/${nativeId}`);
  return `${base}/#/sessions?${params}`;
}

/** 读取 JSON 响应；非 2xx 时抛出服务返回的说明(服务按自己的语言设置返回)。 */
async function readJson(resp: Response): Promise<unknown> {
  const data = (await resp.json().catch(() => ({}))) as { error?: string };
  if (!resp.ok) throw new Error(data.error || t("请求失败({status})", { status: resp.status }));
  return data;
}

/** 搜索会话；signal 用于在输入变化时放弃旧请求。 */
export async function searchSessions(base: string, query: string, signal?: AbortSignal): Promise<SearchPage> {
  return (await readJson(await fetch(searchUrl(base, query), { signal }))) as SearchPage;
}

/**
 * 服务登记表中的一个 agent(`GET /api/agents`)：forkable 为能否从命令行 fork；desktop_app 为恢复时在桌面版中
 * 打开会话的工作目录(不开终端)；fork_note 为 fork 方式与其他几家不同时的说明。
 */
export interface AgentInfo {
  id: AgentId;
  name: string;
  forkable: boolean;
  desktop_app: boolean;
  fork_note: string | null;
}

/** 读取服务的 agent 登记表；旧版服务没有该接口或请求失败时返回内置五家，缺少 forkable、desktop_app 时按原行为处理。 */
export async function fetchAgents(base: string): Promise<AgentInfo[]> {
  const builtin = Object.entries(AGENT_NAMES).map(([id, name]) => ({
    id,
    name,
    forkable: true,
    desktop_app: false,
    fork_note: null,
  }));
  try {
    const resp = await fetch(`${base}/api/agents`);
    if (!resp.ok) return builtin;
    const list = (await resp.json()) as (Omit<AgentInfo, "forkable" | "desktop_app"> & {
      forkable?: boolean;
      desktop_app?: boolean;
    })[];
    return list.map(({ id, name, forkable, desktop_app, fork_note }) => ({
      id,
      name,
      forkable: forkable ?? true,
      desktop_app: desktop_app ?? false,
      fork_note,
    }));
  } catch {
    return builtin;
  }
}

/** 读取首页，取出访问令牌与服务界面语言；首页不是本服务时两者都为 null。 */
export async function fetchHome(base: string): Promise<{ token: string | null; lang: Lang | null }> {
  const resp = await fetch(`${base}/`);
  const html = resp.ok ? await resp.text() : "";
  return { token: parseToken(html), lang: parseLang(html) };
}

/** 从首页取当前的访问令牌。 */
async function fetchToken(base: string): Promise<string> {
  const { token } = await fetchHome(base);
  if (!token) throw new Error(t("无法从 Agent 会话索引服务取得访问令牌，请确认服务地址正确"));
  return token;
}

/**
 * 带令牌调用写接口并读取 JSON 响应。每次都现取令牌；遇到 403(取令牌之后服务刚好重启)时重取一次再试。
 * 不带 Origin，服务对没有 Origin 的本机请求只校验令牌。
 */
async function sendWithToken(base: string, method: "POST" | "PUT", path: string, body: unknown): Promise<unknown> {
  for (let attempt = 0; ; attempt++) {
    const token = await fetchToken(base);
    const resp = await fetch(`${base}${path}`, {
      method,
      headers: { "X-Agent-Session-Index-Token": token, "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    if (resp.status === 403 && attempt === 0) continue;
    return readJson(resp);
  }
}

/** 在终端中恢复会话；fork 为 true 时改为基于原会话开一个新会话，原会话不变；dryRun 为 true 时只生成命令不打开终端。 */
export async function launchSession(
  base: string,
  agent: string,
  nativeId: string,
  dryRun: boolean,
  fork = false,
): Promise<LaunchResult> {
  const path = `/api/sessions/${agent}/${encodeURIComponent(nativeId)}/launch`;
  return (await sendWithToken(base, "POST", path, { dry_run: dryRun, fork })) as LaunchResult;
}

/** 一个数据源(agent)最近一次同步的结果。 */
export interface SyncReport {
  agent: AgentId;
  scanned: number;
  updated: number;
  missing: number;
  errors: string[];
}

/** 立即刷新全部已导入的数据源，等同步完成后返回各数据源的结果。 */
export async function syncSources(base: string): Promise<SyncReport[]> {
  const status = (await sendWithToken(base, "POST", "/api/sync", { wait: true })) as {
    last: Record<string, SyncReport>;
  };
  return Object.values(status.last);
}

/** 设置会话别名，空字符串表示删除；返回服务保存的别名(去掉首尾空白，删除时为 null)。别名只存在服务中，不改动 agent 的会话。 */
export async function setAlias(base: string, agent: string, nativeId: string, alias: string): Promise<string | null> {
  const path = `/api/sessions/${agent}/${encodeURIComponent(nativeId)}/alias`;
  return ((await sendWithToken(base, "PUT", path, { alias })) as { alias: string | null }).alias;
}

/** 把错误转成给你看的说明：连不上服务时提示启动服务或检查地址，其他错误用原文。 */
export function describeError(err: unknown): string {
  const code = (err as { cause?: { code?: string } } | null)?.cause?.code;
  if (code === "ECONNREFUSED") {
    return t("Agent 会话索引服务没有运行。请先启动 agent-session-index，或在扩展设置中检查服务地址。");
  }
  return err instanceof Error ? err.message : String(err);
}

/**
 * 命中摘要转为 Markdown：命中的关键词加粗，其余文字中的 Markdown 特殊字符转义后原样显示。
 * `highlights` 是按字符(码点)计的 `[起, 止)` 区间，与服务接口一致。
 */
export function snippetMarkdown(snippet: { text: string; highlights: [number, number][] }): string {
  const chars = Array.from(snippet.text);
  const escape = (s: string) => s.replace(/[\\`*_{}[\]()#+\-.!|<>~]/g, "\\$&");
  let out = "";
  let pos = 0;
  for (const [s, e] of snippet.highlights) {
    out += escape(chars.slice(pos, s).join("")) + `**${escape(chars.slice(s, e).join(""))}**`;
    pos = e;
  }
  return out + escape(chars.slice(pos).join(""));
}
