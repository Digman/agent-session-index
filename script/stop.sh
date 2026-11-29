#!/bin/sh
# 停止由 start.sh 启动的 agent-session-index 服务。
# 只向 serve.pid 记录的、且确认是本服务的进程发送 TERM，然后等待它退出。
# 服务没有需要收尾的状态：索引写入都在 SQLite 事务内，回收区操作中断后由下次启动时的对账补完或撤销。
set -eu

if [ -n "${AGENT_SESSION_INDEX_HOME:-}" ]; then DATA=$AGENT_SESSION_INDEX_HOME/data; else DATA=$HOME/.local/share/agent-session-index; fi
PID_FILE=$DATA/serve.pid

if [ ! -f "$PID_FILE" ]; then
  echo "服务没有在运行。"
  exit 0
fi
pid=$(cat "$PID_FILE")
case $(ps -p "$pid" -o comm= 2>/dev/null || true) in
  *agent-session-index) ;;
  *)
    rm -f "$PID_FILE"
    echo "服务没有在运行，已清理过期的进程号记录。"
    exit 0
    ;;
esac

kill -TERM "$pid"
i=0
while kill -0 "$pid" 2>/dev/null; do
  if [ "$i" -ge 100 ]; then
    echo "10 秒内服务没有退出(进程号 ${pid})，可以执行 kill -9 ${pid} 强制结束。" >&2
    exit 1
  fi
  sleep 0.1
  i=$((i + 1))
done
rm -f "$PID_FILE"
echo "服务已停止(进程号 ${pid})。"
