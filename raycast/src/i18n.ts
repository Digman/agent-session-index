/**
 * 界面文字的中英文对照：代码里写中文原文 `t("中文")`，英文界面时在 EN 中按原文查找，查不到就用原文。
 * 原文中的 `{name}` 由 vars 替换；需要单复数的英文条目写成函数。
 * 语言跟随 Agent Session Index 服务(首页 `<html lang>`)，服务不可用时用系统语言，见 search-sessions.tsx。
 * 英文与网页 web/i18n.js 中的同义条目保持一致。
 */

export type Lang = "zh" | "en";
type Vars = Record<string, string | number>;

/** 英文单复数：1 用单数，其余用复数。 */
const n1 = (n: string | number, one: string, many: string) => `${n} ${Number(n) === 1 ? one : many}`;

const EN: Record<string, string | ((v: Vars) => string)> = {
  // 服务客户端(api.ts)
  "服务地址只能是本机地址，例如 http://127.0.0.1:7788":
    "The service URL must be a local address, for example http://127.0.0.1:7788",
  "Agent 会话索引服务没有运行。请先启动 agent-session-index，或在扩展设置中检查服务地址。":
    "The Agent Session Index service is not running. Start agent-session-index first, or check the service URL in the extension preferences.",
  "请求失败({status})": "Request failed ({status})",
  "无法从 Agent 会话索引服务取得访问令牌，请确认服务地址正确":
    "Could not get an access token from the Agent Session Index service. Check that the service URL is correct.",

  // 列表与动作(search-sessions.tsx)
  "搜索标题或对话内容，多个关键词用空格分隔": "Search titles and conversations",
  未命名会话: "Untitled session",
  原始会话已不存在: "Original session gone",
  "{n} 条记录": ({ n }) => n1(n, "record", "records"),
  "找到 {n} 个会话": ({ n }) => `${n1(n, "session", "sessions")} found`,
  "共 {n} 个会话，按最后更新排序": ({ n }) => `${n1(n, "session", "sessions")}, most recently updated first`,
  没有匹配的会话: "No matching sessions",
  还没有会话: "No sessions yet",
  "在 Agent 会话索引网页的“数据源”页导入会话":
    "Import sessions on the Sources page of the Agent Session Index web page",
  无法搜索会话: "Could not search sessions",
  打开扩展设置: "Open Extension Preferences",
  恢复会话: "Resume Session",
  "Fork 会话": "Fork Session",
  在网页中查看: "View in Browser",
  复制恢复命令: "Copy Resume Command",
  复制工作目录: "Copy Working Directory",
  "复制会话 ID": "Copy Session ID",
  起别名: "Add Alias",
  改别名: "Edit Alias",
  别名: "Alias",
  原标题: "Original Title",
  状态: "Status",
  工作目录: "Working Directory",
  最后更新: "Updated",
  记录数: "Records",
  "会话 ID": "Session ID",
  保存别名: "Save Alias",
  别名已保存: "Alias saved",
  别名已删除: "Alias removed",
  保存别名失败: "Could not save the alias",
  给这个会话起个好记的名字: "Give this session a name you will remember",
  "最多 80 个字。别名只保存在 Agent 会话索引中，不改动 agent 的会话；清空后保存即删除别名。":
    "Up to 80 characters. The alias is stored only in Agent Session Index and does not change the agent's session. Clear it and save to remove the alias.",
  刷新数据源: "Refresh Sources",
  "正在刷新数据源…": "Refreshing sources…",
  "数据源已刷新，更新了 {n} 个会话": ({ n }) => `Sources refreshed; ${n1(n, "session", "sessions")} updated`,
  "数据源已刷新，{n} 个数据源有错误": ({ n }) => `Sources refreshed; ${n1(n, "source has", "sources have")} errors`,
  刷新数据源失败: "Could not refresh sources",
  "换个关键词试试，或按 ⌘R 刷新数据源": "Try other keywords, or press ⌘R to refresh sources",

  // 恢复与 fork 的结果提示
  "正在恢复会话…": "Resuming session…",
  "正在 fork 会话…": "Forking session…",
  "已在终端中恢复 {agent} 会话": "Resumed the {agent} session in the terminal",
  "已在 {agent} 中打开工作目录，请在任务列表中选择这个会话":
    "Opened the working directory in {agent}; pick this session in its task list",
  "已在终端中 fork {agent} 会话": "Forked the {agent} session in the terminal",
  "已在终端中 fork {agent} 会话。{note}": "Forked the {agent} session in the terminal. {note}",
  没能打开终端: "Could not open the terminal",
  "命令已复制，可在终端中粘贴执行": "Command copied. Paste it into a terminal to run it.",
  恢复会话失败: "Could not resume the session",
  "Fork 会话失败": "Could not fork the session",
  "命令已复制，只能使用一次": "Command copied. It works only once.",
  复制命令失败: "Could not copy the command",
};

let current: Lang = "zh";

/** 设置界面语言；命令启动时按服务首页的语言设置一次。 */
export function setLang(lang: Lang): void {
  current = lang;
}

/** 当前界面语言。 */
export function getLang(): Lang {
  return current;
}

/** macOS 系统语言：中文环境用中文，其余用英文。服务不可用、取不到服务语言时使用。 */
export function systemLang(): Lang {
  return Intl.DateTimeFormat().resolvedOptions().locale.toLowerCase().startsWith("zh") ? "zh" : "en";
}

/** 按当前语言返回界面文字；vars 替换原文中的 `{name}` 占位。 */
export function t(zh: string, vars: Vars = {}): string {
  const en = current === "en" ? EN[zh] : undefined;
  const text = typeof en === "function" ? en(vars) : (en ?? zh);
  return text.replace(/\{(\w+)\}/g, (all, key: string) => (key in vars ? String(vars[key]) : all));
}
