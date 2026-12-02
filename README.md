<img src="docs/app-icon.svg" alt="" width="96">

# Agent Session Index

简体中文 | [English](README.en.md)

在一个本机网页里搜索、查看和恢复 Claude Code、Codex、OpenCode、Grok Build、Gemini CLI、ZCode、Antigravity CLI 的会话。

单个程序，网页已打包在程序里；服务只监听 `127.0.0.1`，不会把数据发到网络上。只支持 macOS。

![会话页：左侧是各 agent 的会话列表，右侧是选中会话的完整对话](docs/screenshots/sessions-zh.png)

## 功能

- **导入**：读取各 agent 在本机保存的会话，建立自己的索引；导入和同步不会修改 agent 的原始数据。
- **搜索**：按关键词搜索标题和对话内容，支持中文，多个关键词用空格分隔；可按 agent、工作目录、最近天数筛选。结果按相关度排序，标题和你自己的提问命中排在前面，最近更新的会话适当靠前；也可以改为按最后更新排序。
- **查看**：完整的对话记录，可以只看用户、助手或工具调用；关键词高亮，并能在命中之间跳转。可以给会话起别名，别名只保存在本工具中，搜索时按标题计。
- **恢复**：在 Terminal、iTerm2、Ghostty 或 cmux 中恢复会话，也可以只复制恢复命令。“设置”页只能选已安装的终端，第一次运行时自动选中一个已安装的。
- **Fork**：基于一个会话开一个新会话继续，原会话不变。Claude Code、Codex、Grok Build 用各自的 fork 命令；OpenCode 用精简界面 `mini` 打开；Gemini CLI 没有 fork 命令，改为导入会话文件，只带文字消息；ZCode、Antigravity 不能从命令行 fork，可以恢复会话后在会话中输入 `/fork`。
- **接续**：把一个会话交给另一个 agent 继续。接续到 ZCode 时，在 ZCode 桌面版中打开原工作目录，交接提示复制到剪贴板，新建任务后粘贴发送。
- **导出**：Markdown 或 JSON。
- **批量操作**：搜索结果可以勾选，支持 Shift 范围选择和“选择全部符合条件的”(最多 1000 个)，然后批量移入回收区、导出为 zip 或复制会话 ID。回收区可以搜索标题、对话内容和会话 ID，按 agent 和状态筛选，勾选后批量还原、彻底删除或导出。
- **清理与回收区**：按条件把会话批量移入回收区，可以还原，也可以彻底删除。删除分两级：先从 agent 中删除原始会话，本工具仍保留对话文字，可以搜索和查看；不再需要时，再删除本工具中保留的记录。OpenCode、ZCode、Antigravity 的会话暂不支持删除。
- **同步**：服务启动时和定时同步(默认每 10 分钟)，可以在“设置”页修改。同步只读取本机文件，不调用 AI，也不消耗 token。
- **界面**：中文和英文界面，浅色和深色外观，都可以在“设置”页选择，默认跟随系统。
- **接入其他工具**：Raycast、Alfred 和脚本可以通过本机接口搜索、恢复会话，接口说明和可复制的示例见网页中的“接口”页。

## 安装

### 使用打包好的程序

1. 从 [Releases](https://github.com/Jason213/agent-session-index/releases) 下载 `agent-session-index-<版本>-macos.zip` 并解压，Intel 与 Apple 芯片通用，需要 macOS 11 及以上版本。
2. 程序没有经过 Apple 公证，第一次使用前在终端执行下面的命令解除系统拦截，或者双击后到“系统设置 > 隐私与安全性”点“仍要打开”：

   ```sh
   xattr -d com.apple.quarantine <解压目录>/agent-session-index
   ```

3. 双击 `agent-session-index`，会打开一个终端窗口，并在浏览器中打开 <http://127.0.0.1:7788/>。关闭这个终端窗口即停止服务；服务运行时再次双击只会重新打开页面。

压缩包里的 `使用说明.txt` 有更详细的说明。

### 从源码编译

需要 Rust 稳定版(项目使用 edition 2024，已用 rustc 1.100.0 验证)。

```sh
cargo build --release
./target/release/agent-session-index              # 启动服务并打开页面
./target/release/agent-session-index serve --port 7799 --no-open
```

也可以用 `script/start.sh` 在后台运行，`script/stop.sh` 停止，`script/restart.sh` 重启。

## 使用

1. 在“数据源”页导入要管理的 agent。
2. 在“会话”页搜索，选中会话后查看对话记录，点“恢复会话”在终端中继续。
3. 第一次恢复会话时，macOS 会询问是否允许控制终端，请选“允许”。

默认终端为 cmux 时，优先在当前选中、前台仅有 Shell 的终端分屏中恢复；恢复前发送 Ctrl+C，清空其中尚未执行的输入草稿。正在运行其他前台程序、没有合适的选中终端或无法确认进程状态时，新建 workspace。恢复期间请避免同时向目标分屏输入；自定义 Ctrl+C 绑定可能影响清空行为。

界面语言默认跟随 macOS 的首选语言：中文时显示中文，其他语言显示英文，可以在“设置 > 语言”中修改。

关于 Gemini CLI：Gemini CLI 每次启动都会按保留期自动清理旧会话。为避免恢复时删掉历史数据，只有你在 Gemini 的设置中把 `general.sessionRetention.enabled` 设为 `false` 后，本工具才会启动 Gemini 恢复会话；本工具不会替你修改 agent 的配置。

关于 ZCode 与 Antigravity：
- ZCode 桌面版与命令行共用同一批会话，本工具都能导入。ZCode 桌面版没有带终端界面，恢复会话时会在 ZCode 桌面版中打开会话的工作目录，不打开终端；桌面版不能直接定位到某个会话，请在左侧任务列表中选择。
- Antigravity 只导入 Antigravity CLI(`agy`)的会话。本工具读的是 agy 自己维护的对话文字，只显示你的提问和 AI 的回复，没有工具调用，会话标为“仅预览”；还没有对话文字的会话不会出现。

### 后台运行与升级

双击运行时服务跑在一个终端窗口里，关掉窗口服务就停。装成后台服务后，登录时自动运行，不需要开着窗口。在程序所在的文件夹中执行时，命令写成 `./agent-session-index`：

```sh
agent-session-index service install     # 安装并立即启动；换了 PATH 后再执行一次即可更新
agent-session-index service status      # 查看是否在运行
agent-session-index service restart     # 重启
agent-session-index service uninstall   # 卸载，配置与索引保留
agent-session-index upgrade             # 从 GitHub 下载最新版本并替换，装了后台服务时自动重启
```

- 安装时程序会复制到 `~/.local/share/agent-session-index/bin/`，并记下当前终端的 PATH，后台服务才能找到 claude、codex 等命令；日志在 `~/.local/share/agent-session-index/service.log`。
- 只有执行 `upgrade` 时才会访问 GitHub，其他时候不联网。`upgrade --force` 可以重装当前版本。
- 默认终端选 cmux 时，后台服务一般也能直接在 cmux 中恢复会话；如果提示 cmux 拒绝连接，请在 cmux 设置 > Automation 中把 socket 控制模式改为 password，或改用其他终端。

## Raycast 扩展

仓库的 `raycast/` 目录是配套的 Raycast 扩展：在 Raycast 中搜索会话，回车在终端中恢复，⌘⇧F fork，⌘O 在网页中查看，⌘E 起别名，⌘R 立即刷新数据源。界面语言跟随服务的语言设置。

需要先运行本服务，并安装 [Node.js](https://nodejs.org/)：

```sh
cd raycast
npm install
npm run dev
```

看到 `built extension successfully` 后按 Ctrl+C 结束，扩展会保留在 Raycast 中，命令名为 “Search Agent Sessions”，也可以输入“会话”找到它。服务不在默认地址 `http://127.0.0.1:7788` 时，在扩展设置的 Service URL 中修改。

## 数据与安全

- 配置文件：`~/.config/agent-session-index/config.toml`；索引与回收区：`~/.local/share/agent-session-index/`。设置环境变量 `AGENT_SESSION_INDEX_HOME` 后，两者都放在该目录下。
- 除了回收区的移入、还原和彻底删除，本工具不写任何 agent 的原始数据；读取 agent 的 SQLite 数据库时只读打开。
- 所有请求都校验 `Host`；修改类请求需要带上每次启动时生成的令牌，并校验 `Origin`，防止其他网页冒用。

## 开发

```sh
cargo test                                   # 单元测试与接口测试
cargo clippy --all-targets -- -D warnings
node --check web/app.js                      # 前端没有构建步骤
node script/check-i18n.mjs                   # 检查界面文字是否都有英文
script/package.sh                            # 打包通用 macOS 版本到 target/dist/
```

- 开发时用 `AGENT_SESSION_INDEX_HOME` 把配置和索引放到临时目录，不要写入默认目录。
- 改了 `web/` 下的文件要重新编译，网页在编译时打进程序。
- 界面文字：网页在 `web/app.js` 中写 `t('中文原文')`，英文写在 `web/i18n.js`；后端用 `tr("中文", "English")` 或 `t!(…)`。`node script/check-i18n.mjs` 会报出没有英文的文字。
- 打包需要两个编译目标(`rustup target add aarch64-apple-darwin x86_64-apple-darwin`)和 [cargo-about](https://github.com/EmbarkStudios/cargo-about)(`cargo install --locked cargo-about`)，后者用来生成第三方组件许可清单。

## 许可

本项目按 [MIT 协议](LICENSE) 开源。

依赖的第三方组件都使用宽松协议(MIT、Apache-2.0、BSD-3-Clause、Zlib、Unlicense、BSL-1.0、Unicode-3.0)，清单与许可原文随打包好的程序附在 `第三方组件许可.txt` 中，也可以用下面的命令生成：

```sh
cargo about generate --offline --locked -c script/about.toml -o third-party-licenses.txt script/about.hbs
```

经 rusqlite 编译进程序的 SQLite 属于公有领域。网页中的 agent 图标取自 [SVG Logos](https://github.com/gilbarbara/logos)，CC0-1.0 授权，来源见 `web/icons/credits.json`。

## 商标说明

Claude Code、Codex、OpenCode、Grok Build、Gemini CLI、ZCode、Antigravity 的名称与图标是各自所有者的商标。本项目是独立项目，与它们的开发方没有关联，也没有获得其认可；名称和图标只用来标识对应的 agent。
