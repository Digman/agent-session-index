#!/bin/sh
# 重启 agent-session-index 服务：先停止，再编译并启动，不另开浏览器标签页；参数原样传给 start.sh。
# 重启后已打开页面的令牌失效，刷新页面即可。
set -eu

DIR=$(cd "$(dirname "$0")" && pwd -P)
"$DIR/stop.sh"
"$DIR/start.sh" --no-open "$@"
