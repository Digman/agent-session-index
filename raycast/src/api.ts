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

export type AgentId = "claude" | "codex" | "opencode" | "grok" | "gemini";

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

/** 长路径只留最后两段，例如 …/project/go-worker-115。 */
export function shortPath(path: string): string {
  const parts = path.split("/").filter(Boolean);
  return parts.length > 2 ? `…/${parts.slice(-2).join("/")}` : path;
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
 * 在终端中恢复会话；fork 为 true 时改为基于原会话开一个新会话，原会话不变；dryRun 为 true 时只生成命令不打开终端。
 * 每次都现取令牌；遇到 403(取令牌之后服务刚好重启)时重取一次再试。
 */
export async function launchSession(
  base: string,
  agent: string,
  nativeId: string,
  dryRun: boolean,
  fork = false,
): Promise<LaunchResult> {
  const url = `${base}/api/sessions/${agent}/${encodeURIComponent(nativeId)}/launch`;
  for (let attempt = 0; ; attempt++) {
    const token = await fetchToken(base);
    const resp = await fetch(url, {
      method: "POST",
      headers: { "X-Agent-Session-Index-Token": token, "Content-Type": "application/json" },
      body: JSON.stringify({ dry_run: dryRun, fork }),
    });
    if (resp.status === 403 && attempt === 0) continue;
    return (await readJson(resp)) as LaunchResult;
  }
}

/** 把错误转成给你看的说明：连不上服务时提示启动服务或检查地址，其他错误用原文。 */
export function describeError(err: unknown): string {
  const code = (err as { cause?: { code?: string } } | null)?.cause?.code;
  if (code === "ECONNREFUSED") {
    return t("Agent 会话索引服务没有运行。请先启动 agent-session-index，或在扩展设置中检查服务地址。");
  }
  return err instanceof Error ? err.message : String(err);
}
