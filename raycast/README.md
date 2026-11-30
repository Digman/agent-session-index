# Agent Session Index for Raycast

简体中文 | [English](#english)

在 Raycast 中搜索本机 AI 编程 agent 的会话，回车在终端中恢复，⌘⇧F fork，⌘O 在网页中查看，⌘E 起别名；搜不到或数据不是最新时按 ⌘R 立即刷新数据源。数据来自 [Agent Session Index](../README.md) 本机服务，界面语言跟随服务的语言设置。

安装：先运行 Agent Session Index 服务，再在本目录执行 `npm install && npm run dev`，看到 `built extension successfully` 后按 Ctrl+C，扩展会保留在 Raycast 中。服务地址不是 `http://127.0.0.1:7788` 时，在扩展设置的 Service URL 中修改。

开发：`npm test` 运行单元测试，`npm run lint` 检查代码与配置。

## English

Search your local AI coding agent sessions in Raycast, press Return to resume one in the terminal, ⌘⇧F to fork it, ⌘O to open it in the web page, or ⌘E to give it an alias. If a session is missing or out of date, press ⌘R to refresh the sources right away. Data comes from the local [Agent Session Index](../README.en.md) service, and the language follows the service's language setting.

Install: start the Agent Session Index service, then run `npm install && npm run dev` in this folder. Once you see `built extension successfully`, press Ctrl+C; the extension stays in Raycast. If the service is not at `http://127.0.0.1:7788`, change Service URL in the extension preferences.

Development: `npm test` runs the unit tests and `npm run lint` checks the code and manifest.
