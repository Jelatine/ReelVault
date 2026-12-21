#!/usr/bin/env bash
# Install or upgrade ReelVault (single Rust binary) on Ubuntu / Debian.
# Run from an extracted release archive or repo root (after `make build`):
#   sudo ./deploy/install.sh
set -euo pipefail

APP_DIR=/opt/reelvault
DATA_DIR=/var/lib/reelvault
CONF_DIR=/etc/reelvault
SRC_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [[ $EUID -ne 0 ]]; then
  echo "请使用 root 运行: sudo $0" >&2
  exit 1
fi

BIN_SRC=""
if [[ -x "$SRC_DIR/reelvault" ]]; then
  BIN_SRC="$SRC_DIR/reelvault"
elif [[ -x "$SRC_DIR/server/target/release/reelvault" ]]; then
  BIN_SRC="$SRC_DIR/server/target/release/reelvault"
else
  echo "找不到 reelvault 二进制文件，请使用 Release 发布包或先执行 make build" >&2
  exit 1
fi

STATIC_SRC=""
if [[ -f "$SRC_DIR/static/index.html" ]]; then
  STATIC_SRC="$SRC_DIR/static"
elif [[ -f "$SRC_DIR/frontend/dist/index.html" ]]; then
  STATIC_SRC="$SRC_DIR/frontend/dist"
else
  echo "缺少前端文件 static/index.html，请使用 Release 发布包或先执行 make build" >&2
  exit 1
fi

RES_SRC=""
if [[ -d "$SRC_DIR/resources" ]]; then
  RES_SRC="$SRC_DIR/resources"
elif [[ -d "$SRC_DIR/server/resources" ]]; then
  RES_SRC="$SRC_DIR/server/resources"
fi

for binary in ffmpeg ffprobe; do
  command -v "$binary" >/dev/null || { echo "请先安装 $binary" >&2; exit 1; }
done

echo "==> 创建用户与目录"
id reelvault >/dev/null 2>&1 || useradd --system --home "$DATA_DIR" --shell /usr/sbin/nologin reelvault
mkdir -p "$APP_DIR" "$DATA_DIR" "$CONF_DIR"
chown reelvault:reelvault "$DATA_DIR"

echo "==> 复制程序文件到 $APP_DIR"
install -m 0755 "$BIN_SRC" "$APP_DIR/reelvault"
rm -rf "$APP_DIR/static" "$APP_DIR/resources"
cp -r "$STATIC_SRC" "$APP_DIR/static"
if [[ -n "$RES_SRC" ]]; then
  cp -r "$RES_SRC" "$APP_DIR/resources"
fi
chown -R reelvault:reelvault "$APP_DIR"

if [[ ! -f "$CONF_DIR/reelvault.env" ]]; then
  echo "==> 写入默认配置 $CONF_DIR/reelvault.env"
  cp "$SRC_DIR/deploy/reelvault.env.example" "$CONF_DIR/reelvault.env"
  chmod 640 "$CONF_DIR/reelvault.env"
  chown root:reelvault "$CONF_DIR/reelvault.env"
fi

echo "==> 配置 systemd 服务"
cp "$SRC_DIR/deploy/reelvault.service" /etc/systemd/system/reelvault.service
systemctl daemon-reload
systemctl enable reelvault >/dev/null
systemctl restart reelvault

PORT=$(grep -E '^REELVAULT_PORT=' "$CONF_DIR/reelvault.env" | cut -d= -f2 || true)
echo
echo "ReelVault 已启动: http://$(hostname -I | awk '{print $1}'):${PORT:-34123}"
echo "配置文件: $CONF_DIR/reelvault.env   数据目录: $DATA_DIR"
echo "查看日志: journalctl -u reelvault -f"
