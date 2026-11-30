import {
  Action,
  ActionPanel,
  Clipboard,
  Color,
  Form,
  Icon,
  List,
  Toast,
  getPreferenceValues,
  openExtensionPreferences,
  showHUD,
  showToast,
  useNavigation,
} from "@raycast/api";
import { usePromise } from "@raycast/utils";
import { ReactNode, useRef, useState } from "react";
import {
  AGENT_NAMES,
  AgentId,
  SearchItem,
  SessionMeta,
  describeError,
  fetchHome,
  launchSession,
  normalizeServiceUrl,
  searchSessions,
  setAlias,
  shortPath,
  syncSources,
  webUrl,
} from "./api";
import { Lang, getLang, setLang, systemLang, t } from "./i18n";

/** 扩展设置：Agent Session Index 本机服务地址，留空用默认地址。 */
interface Preferences {
  serviceUrl?: string;
}

const WEEKDAYS = ["日", "一", "二", "三", "四", "五", "六"];
const WEEKDAYS_EN = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS_EN = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const pad = (n: number) => String(n).padStart(2, "0");

/** 毫秒时间格式化：中文为“2026年11月27日(周五) 15:15”，英文为“Fri, Nov 27, 2026 15:15”，与网页一致。 */
function fmtTime(ms: number | null): string {
  if (!ms) return "-";
  const d = new Date(ms);
  const hm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  if (getLang() === "en")
    return `${WEEKDAYS_EN[d.getDay()]}, ${MONTHS_EN[d.getMonth()]} ${d.getDate()}, ${d.getFullYear()} ${hm}`;
  return `${d.getFullYear()}年${pad(d.getMonth() + 1)}月${pad(d.getDate())}日(周${WEEKDAYS[d.getDay()]}) ${hm}`;
}

/** fork 成功后的提示；OpenCode 与 Gemini 的 fork 方式和其他三家不同，提示里说明差异。 */
function forkDone(agent: AgentId): string {
  if (agent === "opencode") return t("已在终端中 fork OpenCode 会话，用精简界面 mini 打开");
  if (agent === "gemini") return t("已在终端中 fork Gemini CLI 会话，只带文字消息");
  return t("已在终端中 fork {agent} 会话", { agent: AGENT_NAMES[agent] });
}

/**
 * 在终端中恢复会话；fork 为 true 时改为基于原会话开一个新会话，原会话不变。
 * 没能打开终端时把命令复制到剪贴板，提示到终端里粘贴执行。
 */
async function launch(base: string, m: SessionMeta, fork: boolean) {
  const toast = await showToast({
    style: Toast.Style.Animated,
    title: fork ? t("正在 fork 会话…") : t("正在恢复会话…"),
  });
  try {
    const r = await launchSession(base, m.agent, m.native_id, false, fork);
    if (r.launched) {
      await showHUD(fork ? forkDone(m.agent) : t("已在终端中恢复 {agent} 会话", { agent: AGENT_NAMES[m.agent] }));
      return;
    }
    await Clipboard.copy(r.command);
    toast.style = Toast.Style.Failure;
    toast.title = r.error ?? t("没能打开终端");
    toast.message = t("命令已复制，可在终端中粘贴执行");
  } catch (e) {
    toast.style = Toast.Style.Failure;
    toast.title = fork ? t("Fork 会话失败") : t("恢复会话失败");
    toast.message = describeError(e);
  }
}

/** 立即刷新全部数据源，完成后重新搜索；搜索不到或数据不及时时用。 */
async function refreshSources(base: string, revalidate: () => void) {
  const toast = await showToast({ style: Toast.Style.Animated, title: t("正在刷新数据源…") });
  try {
    const reports = await syncSources(base);
    revalidate();
    const failed = reports.filter((r) => r.errors.length > 0).length;
    const updated = reports.reduce((n, r) => n + r.updated, 0);
    toast.style = failed ? Toast.Style.Failure : Toast.Style.Success;
    toast.title = failed
      ? t("数据源已刷新，{n} 个数据源有错误", { n: failed })
      : t("数据源已刷新，更新了 {n} 个会话", { n: updated });
  } catch (e) {
    toast.style = Toast.Style.Failure;
    toast.title = t("刷新数据源失败");
    toast.message = describeError(e);
  }
}

/** 给会话起别名或改别名，清空后保存即删除别名；保存后回到列表并重新搜索。 */
function AliasForm({ item, base, onSaved }: { item: SearchItem; base: string; onSaved: () => void }) {
  const { pop } = useNavigation();
  const m = item.meta;
  async function submit(values: { alias: string }) {
    try {
      const alias = await setAlias(base, m.agent, m.native_id, values.alias);
      await showToast({ style: Toast.Style.Success, title: alias ? t("别名已保存") : t("别名已删除") });
      onSaved();
      pop();
    } catch (e) {
      await showToast({ style: Toast.Style.Failure, title: t("保存别名失败"), message: describeError(e) });
    }
  }
  return (
    <Form
      navigationTitle={item.alias ? t("改别名") : t("起别名")}
      actions={
        <ActionPanel>
          <Action.SubmitForm title={t("保存别名")} icon={Icon.Check} onSubmit={submit} />
        </ActionPanel>
      }
    >
      <Form.TextField
        id="alias"
        title={t("别名")}
        placeholder={t("给这个会话起个好记的名字")}
        defaultValue={item.alias ?? ""}
        info={t("最多 80 个字。别名只保存在 Agent 会话索引中，不改动 agent 的会话；清空后保存即删除别名。")}
      />
      <Form.Description title={t("原标题")} text={m.title || t("未命名会话")} />
    </Form>
  );
}

/** 只生成恢复命令并复制，不打开终端。 */
async function copyCommand(base: string, m: SessionMeta) {
  try {
    const r = await launchSession(base, m.agent, m.native_id, true);
    await Clipboard.copy(r.command);
    await showHUD(t("命令已复制，只能使用一次"));
  } catch (e) {
    await showToast({ style: Toast.Style.Failure, title: t("复制命令失败"), message: describeError(e) });
  }
}

function SessionItem({
  item,
  base,
  query,
  refresh,
  onAliasSaved,
}: {
  item: SearchItem;
  base: string;
  query: string;
  refresh: ReactNode;
  onAliasSaved: () => void;
}) {
  const m = item.meta;
  const missing = item.status === "missing";
  const view = (
    <Action.OpenInBrowser
      title={t("在网页中查看")}
      url={webUrl(base, m.agent, m.native_id, query)}
      shortcut={{ modifiers: ["cmd"], key: "o" }}
    />
  );
  return (
    <List.Item
      // 资源目录里的 agent-*@dark.png 会在暗色主题下自动替换。
      icon={{ source: `agent-${m.agent}.png` }}
      title={item.alias || m.title || t("未命名会话")}
      subtitle={m.cwd ? shortPath(m.cwd) : undefined}
      accessories={[
        ...(missing ? [{ tag: { value: t("原始会话已不存在"), color: Color.Orange } }] : []),
        { text: t("{n} 条记录", { n: m.message_count }) },
        { text: fmtTime(m.updated_at), tooltip: t("最后更新：{time}", { time: fmtTime(m.updated_at) }) },
      ]}
      actions={
        <ActionPanel>
          {missing ? (
            view
          ) : (
            <Action title={t("恢复会话")} icon={Icon.Terminal} onAction={() => launch(base, m, false)} />
          )}
          {missing ? null : (
            <Action
              title={t("Fork 会话")}
              icon={Icon.Duplicate}
              shortcut={{ modifiers: ["cmd", "shift"], key: "f" }}
              onAction={() => launch(base, m, true)}
            />
          )}
          <Action.Push
            title={item.alias ? t("改别名") : t("起别名")}
            icon={Icon.Pencil}
            shortcut={{ modifiers: ["cmd"], key: "e" }}
            target={<AliasForm item={item} base={base} onSaved={onAliasSaved} />}
          />
          {missing ? null : view}
          {missing ? null : (
            <Action
              title={t("复制恢复命令")}
              icon={Icon.Clipboard}
              shortcut={{ modifiers: ["cmd", "shift"], key: "c" }}
              onAction={() => copyCommand(base, m)}
            />
          )}
          {m.cwd ? (
            <Action.CopyToClipboard
              title={t("复制工作目录")}
              content={m.cwd}
              shortcut={{ modifiers: ["cmd", "shift"], key: "d" }}
            />
          ) : null}
          <Action.CopyToClipboard
            title={t("复制会话 ID")}
            content={m.native_id}
            shortcut={{ modifiers: ["cmd", "shift"], key: "i" }}
          />
          <ActionPanel.Section>{refresh}</ActionPanel.Section>
        </ActionPanel>
      }
    />
  );
}

/** 服务界面语言：读首页 `<html lang>`；服务没运行或是旧版服务时用系统语言。 */
async function serviceLang(base: string): Promise<Lang> {
  try {
    return (await fetchHome(base)).lang ?? systemLang();
  } catch {
    return systemLang();
  }
}

/**
 * 搜索本机 AI Agent 会话，在终端中恢复或 fork。数据来自 Agent Session Index 本机服务，搜索在服务端完成。
 * 查询为空时列出全部会话(按最后更新排序)，方便直接恢复最近的会话。界面语言跟随服务，命令启动时确定一次。
 */
export default function Command() {
  const [query, setQuery] = useState("");
  const abortable = useRef<AbortController>();
  const serviceUrl = getPreferenceValues<Preferences>().serviceUrl;
  let base = "";
  let badConfig = false;
  try {
    base = normalizeServiceUrl(serviceUrl);
  } catch {
    badConfig = true;
  }
  const { data: fetchedLang } = usePromise(serviceLang, [base], { execute: !badConfig });
  const lang = badConfig ? systemLang() : fetchedLang;
  // 语言确定前不渲染文字，避免先中文后英文的闪动；t() 读模块级语言，所以在生成任何文字前设置。
  if (lang) setLang(lang);

  const q = query.trim();
  // 输入变化时 usePromise 会中止上一次请求，晚到的旧结果不会覆盖新结果。
  const { data, isLoading, error, revalidate } = usePromise(
    (b: string, text: string) => searchSessions(b, text, abortable.current?.signal),
    [base, q],
    { abortable, execute: !badConfig, onError: () => undefined },
  );
  if (!lang) return <List isLoading />;
  // 配置错误的说明在语言确定后再生成，保证与界面语言一致。
  let configError = "";
  if (badConfig) {
    try {
      normalizeServiceUrl(serviceUrl);
    } catch (e) {
      configError = describeError(e);
    }
  }
  const problem = configError || (error ? describeError(error) : "");
  const refresh = (
    <Action
      title={t("刷新数据源")}
      icon={Icon.ArrowClockwise}
      shortcut={{ modifiers: ["cmd"], key: "r" }}
      onAction={() => refreshSources(base, revalidate)}
    />
  );

  return (
    <List
      isLoading={isLoading}
      filtering={false}
      throttle
      onSearchTextChange={setQuery}
      searchBarPlaceholder={t("搜索标题或对话内容，多个关键词用空格分隔")}
    >
      {problem ? (
        <List.EmptyView
          icon={Icon.Warning}
          title={t("无法搜索会话")}
          description={problem}
          actions={
            <ActionPanel>
              <Action title={t("打开扩展设置")} icon={Icon.Gear} onAction={openExtensionPreferences} />
            </ActionPanel>
          }
        />
      ) : (
        <>
          <List.EmptyView
            icon={Icon.MagnifyingGlass}
            title={q ? t("没有匹配的会话") : t("还没有会话")}
            description={q ? t("换个关键词试试，或按 ⌘R 刷新数据源") : t("在 Agent 会话索引网页的“数据源”页导入会话")}
            actions={<ActionPanel>{refresh}</ActionPanel>}
          />
          <List.Section
            title={
              q
                ? t("找到 {n} 个会话", { n: data?.total ?? 0 })
                : t("共 {n} 个会话，按最后更新排序", { n: data?.total ?? 0 })
            }
          >
            {data?.items.map((item) => (
              <SessionItem
                key={`${item.meta.agent}/${item.meta.native_id}`}
                item={item}
                base={base}
                query={q}
                refresh={refresh}
                onAliasSaved={revalidate}
              />
            ))}
          </List.Section>
        </>
      )}
    </List>
  );
}
