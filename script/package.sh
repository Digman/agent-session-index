#!/bin/sh
# 打包可以直接发给别人使用的 macOS 版本：Intel 与 Apple 芯片通用的单个程序，加上使用说明、本项目的 MIT 许可
# 和第三方组件许可清单，压缩成 zip，输出到 target/dist/agent-session-index-<版本>-macos.zip。
# 前端在编译时已打进程序，对方不需要 Rust 环境。
# 需要先安装两个编译目标和 cargo-about：
#   rustup target add aarch64-apple-darwin x86_64-apple-darwin
#   cargo install --locked cargo-about
# 只做 ad-hoc 签名、没有经过 Apple 公证，对方第一次打开会被系统拦截，处理方法写在使用说明里。
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
cd "$ROOT"
if ! command -v cargo-about >/dev/null 2>&1; then
  echo "需要先安装 cargo-about：cargo install --locked cargo-about" >&2
  exit 1
fi
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
NAME=agent-session-index-$VERSION-macos
OUT=$ROOT/target/dist
STAGE=$OUT/$NAME

# 程序里的出错位置带有源码路径，把主目录替换为 ~，不把本机用户名和目录结构带给对方。
for target in aarch64-apple-darwin x86_64-apple-darwin; do
  RUSTFLAGS="--remap-path-prefix=$HOME=~" cargo build --release --quiet --target "$target"
done

rm -rf "$STAGE" "$OUT/$NAME.zip"
mkdir -p "$STAGE"
lipo -create -output "$STAGE/agent-session-index" \
  target/aarch64-apple-darwin/release/agent-session-index \
  target/x86_64-apple-darwin/release/agent-session-index
# 合并后重新做 ad-hoc 签名并校验；Apple 芯片只运行签名有效的程序。
codesign --force --sign - "$STAGE/agent-session-index"
codesign --verify "$STAGE/agent-session-index"
cp script/dist-readme.txt "$STAGE/使用说明.txt"
cp LICENSE "$STAGE/LICENSE.txt"
# 程序里编译进的第三方组件要随程序附上各自的版权与许可声明；配置与模板见 script/about.toml、about.hbs。
cargo about generate --offline --locked -c script/about.toml -o "$STAGE/第三方组件许可.txt" script/about.hbs
# ditto 保留可执行权限；直接发送单个文件可能丢失可执行权限，所以压缩后再发。
(cd "$OUT" && ditto -c -k --norsrc --noextattr --keepParent "$NAME" "$NAME.zip")

lipo -info "$STAGE/agent-session-index"
echo "已生成 $OUT/$NAME.zip"
