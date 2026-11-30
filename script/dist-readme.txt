Agent Session Index(agent-session-index)：本机 AI Agent 会话索引

在一个网页里搜索、查看、恢复本机 Claude Code、Codex、OpenCode、Grok Build、Gemini CLI、ZCode、Antigravity CLI 的会话。
只支持 macOS 11 及以上版本，Intel 与 Apple 芯片都可以使用。服务只在本机运行，不会把数据发到网络上。


一、启动

1. 把 agent-session-index 放到一个固定的位置，例如个人目录下的某个文件夹。
2. 第一次使用前解除系统对下载文件的拦截：打开“终端”，输入 xattr -d com.apple.quarantine 和一个空格，
   再把 agent-session-index 拖进终端窗口，按回车。
   如果跳过这一步直接双击，系统会提示无法打开，此时到“系统设置 > 隐私与安全性”页面底部点“仍要打开”。
3. 双击 agent-session-index，会打开一个终端窗口，并在浏览器中打开 http://127.0.0.1:7788/ 。
4. 服务运行时再次双击只会重新打开页面。关闭这个终端窗口或按 Ctrl+C 即停止服务。

也可以在终端中进入程序所在的文件夹后运行：
  ./agent-session-index                                启动服务并打开页面
  ./agent-session-index serve --port 7799 --no-open    使用其他端口，不打开页面

不想一直开着终端窗口时，装成后台服务，登录后自动运行：
  ./agent-session-index service install      安装并立即启动(换了 PATH 后再执行一次即可更新)
  ./agent-session-index service status       查看是否在运行
  ./agent-session-index service restart      重启
  ./agent-session-index service uninstall    卸载，配置与索引保留
安装时程序会复制到 ~/.local/share/agent-session-index/bin/，并记下当前终端的 PATH，
后台服务才能找到 claude、codex 等命令。日志在 ~/.local/share/agent-session-index/service.log。
默认终端选 cmux 时，后台服务一般也能直接在 cmux 中恢复会话；如果提示 cmux 拒绝连接，
请在 cmux 设置 > Automation 中把 socket 控制模式改为 password，或改用其他终端。

升级到最新版本：
  ./agent-session-index upgrade              从 GitHub 下载最新版本并替换，装了后台服务时自动重启
只有执行 upgrade 时才会访问 GitHub，其他时候不联网。


二、第一次使用

1. 在“数据源”页导入要管理的 agent。导入只读取各 agent 在本机保存的会话，不会修改它们。
2. 第一次在终端中恢复会话时，macOS 会询问是否允许控制终端，请选“允许”。
3. 默认在系统自带的“终端”中恢复会话，可以在“设置”页改成 iTerm2、Ghostty 或 cmux。
4. OpenCode、ZCode、Antigravity 的会话不能在本工具中删除；ZCode、Antigravity 不能从命令行 fork，
   可以恢复会话后在会话中输入 /fork。
5. 恢复 ZCode 会话时会在 ZCode 桌面版中打开会话的工作目录，再在任务列表中选择会话；
   接续到 ZCode 时交接提示会复制到剪贴板，新建任务后粘贴发送。
6. Antigravity 只导入 Antigravity CLI(agy)的对话文字，没有工具调用，会话标为“仅预览”；
   还没有对话文字的会话不会出现。


三、文件位置

- 配置文件：~/.config/agent-session-index/config.toml，可修改端口等设置，改后重启服务生效。
- 索引与回收区：~/.local/share/agent-session-index/
- 不再使用时，装过后台服务的先执行 ./agent-session-index service uninstall，再删除程序和以上两个位置即可。回收区中的会话也会一起删除，需要保留的请先在“回收区”页还原。


四、接入 Raycast、Alfred 等工具

打开网页中的“接口”页，里面有全部接口的说明和可以直接复制使用的示例。


五、许可

agent-session-index 按 MIT 协议开源，见 LICENSE.txt。程序中包含的第三方组件及其许可见“第三方组件许可.txt”。
Claude Code、Codex、OpenCode、Grok Build、Gemini CLI、ZCode、Antigravity 的名称与图标是各自所有者的商标，本程序与它们的开发方没有关联。
