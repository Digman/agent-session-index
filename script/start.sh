#!/bin/sh
# 后台启动 agent-session-index 网页服务，启动前先编译(前端在编译时打进二进制)。
# 参数原样传给 `agent-session-index serve`，例如 --port 8080、--no-open。
# 进程号记在数据目录的 serve.pid，输出追加到 serve.log；设置了 AGENT_SESSION_INDEX_HOME 时数据目录随之改变。
# 服务按启动时的 PATH 查找各 agent 的启动命令，PATH 有变化时需要重启服务。
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
if [ -n "${AGENT_SESSION_INDEX_HOME:-}" ]; then DATA=$AGENT_SESSION_INDEX_HOME/data; else DATA=$HOME/.local/share/agent-session-index; fi
PID_FILE=$DATA/serve.pid
LOG_FILE=$DATA/serve.log
BIN=$ROOT/target/release/agent-session-index
# 服务启动成功时输出的一行，界面语言为中文或英文时分别是“已启动：”和“started: ”，后面跟地址。
STARTED='已启动：|started: '

# 记录的进程仍在运行且确实是本服务时返回 0，进程号存入 pid。
running() {
  [ -f "$PID_FILE" ] || return 1
  pid=$(cat "$PID_FILE")
  case $(ps -p "$pid" -o comm= 2>/dev/null || true) in
    *agent-session-index) return 0 ;;
  esac
  return 1
}

if running; then
  echo "服务已在运行(进程号 ${pid})。"
  grep -E "$STARTED" "$LOG_FILE" 2>/dev/null | tail -n 1 || true
  exit 0
fi

(cd "$ROOT" && cargo build --release --quiet)

mkdir -p "$DATA"
touch "$LOG_FILE"
offset=$(wc -c < "$LOG_FILE")
nohup "$BIN" serve "$@" >> "$LOG_FILE" 2>&1 < /dev/null &
pid=$!
echo "${pid}" > "$PID_FILE"

# 等待本次启动的成功信息，再确认端口可以访问；进程提前退出时打印本次日志。
i=0
while [ "$i" -lt 200 ]; do
  out=$(tail -c +"$((offset + 1))" "$LOG_FILE")
  line=$(printf '%s\n' "$out" | grep -E "$STARTED" || true)
  if [ -n "$line" ]; then
    url=$(printf '%s\n' "$line" | grep -o 'http://[^ ]*')
    if curl -fsS -o /dev/null --max-time 5 "$url"; then
      echo "$line"
      echo "进程号 ${pid}，日志 ${LOG_FILE}"
      exit 0
    fi
    echo "服务已启动但 ${url} 无法访问，请查看日志 ${LOG_FILE}" >&2
    exit 1
  fi
  if ! kill -0 "$pid" 2>/dev/null; then
    rm -f "$PID_FILE"
    echo "启动失败：" >&2
    printf '%s\n' "$out" >&2
    exit 1
  fi
  sleep 0.1
  i=$((i + 1))
done
echo "20 秒内没有等到启动成功信息(进程号 ${pid})，请查看日志 ${LOG_FILE}" >&2
exit 1
