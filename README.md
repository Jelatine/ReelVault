# ReelVault

个人自托管视频库：在线播放、快捷挑片、后台 FFmpeg 编辑与本地视频文件管理。  
基于 **Rust (`axum` + `rusqlite` 内置 FTS5) + FFmpeg + React**，单文件二进制、单端口，零 Python 运行时依赖，可直接运行于 macOS / Linux / Windows 或 Docker。

> 本版本已完全迁移至纯 Rust 后端并兼容既有 `reelvault.db` 数据库（Alembic 0038 schema）；移除了 WebDAV、TOTP 两步验证、Prometheus 指标与审计日志，新增单机免登录模式（`REELVAULT_LOCAL_NO_AUTH=true`）、设置页手动清理历史残留、播放页快捷挑片及本机播放器带进度打开。

![视频库](docs/screenshots/library.jpg)

## 核心特性

**播放与快捷挑片**
- 浏览器原生 Range 流播放、倍速、A-B 循环、进度条悬停雪碧图缩略图、音轨波形图、兼容副本与 HLS 自适应码率
- 播放页快捷挑片按键：`0–5` 评分、`H` 收藏/取消收藏、`X` 移入回收站、`[` / `]` 上一个/下一个视频
- 本机增强操作：一键「显示原文件」（Finder / Explorer / xdg-open）或用外部播放器（mpv / IINA / VLC / PotPlayer 等）带当前播放进度直接打开

**后台 FFmpeg 编辑**（实时 SSE 进度、优先级、暂停/继续、取消、失败重试）
- 剪辑（精确 / 快速无损 / 多段）、旋转/翻转（支持无损显示矩阵旋转）、合并（无损 / 重编码 / 转场）、压缩（H.264 / H.265 / AV1 + VMAF/SSIM 画质评估）、混合编辑
- 裁切（自动检测黑边）、变速、静音、提取音频（MP3/M4A）、格式转换（MP4/WebM/MKV）、封面截取/上传/写入
- 音频处理（增益 / 响度标准化 / 降噪 / 淡入淡出 / 混音）、图片与中文字体水印（内置 Noto Sans CJK）、GIF/WebP 动图导出、画面调整（基础调色 / LUT / 降噪 / 防抖）、片段效果（倒放 / 定格 / 局部慢动作）、画中画与分屏拼接、损坏检测与修复
- 编辑预设 CRUD、批量编辑、完整编辑血缘与一键历史重放

**文件管理与检索**
- 分片断点续传上传、目录导入与监控、多存储位置管理、回收站（自动保留 30 天）、设置页手动清理历史残留（`vision/`、旧审计表等）
- FTS5 全文搜索、中文拼音与首字母搜索、高级筛选与搜索语法（`tag:`、`rating:`、`duration:` 等）、智能文件夹、合集、书签与章节、重复视频检测、自动分组
- 单管理员账号多设备登录与「记住我」令牌轮换；支持严格回环限定（`127.0.0.1` / `::1`）的 `REELVAULT_LOCAL_NO_AUTH=true` 单机免登录模式

## 快速开始

### 源码编译运行（macOS / Linux / Windows）

只需 **Rust 工具链**、**Node.js 22+** 与 **FFmpeg / ffprobe**：

```bash
# macOS 示例
brew install rust ffmpeg-full node

# 编译前端静态资源与 Rust Release 二进制
make build

# 运行（默认数据目录 ./data，端口 34123）
REELVAULT_DATA_DIR=~/ReelVault ./server/target/release/reelvault

# 个人本机使用：开启严格回环免登录模式
REELVAULT_DATA_DIR=~/ReelVault REELVAULT_LOCAL_NO_AUTH=true ./server/target/release/reelvault
```

打开 <http://localhost:34123>。

### 后台服务安装

- **macOS (launchd)**：`./deploy/macos/install-launchd.sh [DATA_DIR]`（卸载加 `--uninstall`）
- **Ubuntu / Debian (systemd)**：执行 `make package` 或解压 Release 包后运行 `sudo ./deploy/install.sh`
- **Windows**：克隆仓库后直接运行 `.\deploy\windows\start.cmd`（支持普通用户免管理员权限：缺失 FFmpeg / Node.js / Rust / MinGW 时会询问并自动安装到用户目录，再自动构建前后端并启动；常用参数：`-AutoInstall`、`-DataDir D:\ReelVault`、`-Port 34123`、`-LocalNoAuth`、`-CheckOnly`、`-Rebuild`、`-Install`、`-Uninstall`）
- **Docker**：`make docker && docker compose up -d`（如需 HTTPS + HTTP/2，加 `--profile https`）

### 数据库备份与恢复

在「设置 → 存储 → 备份与恢复」中导出元数据 ZIP 压缩包，或通过命令行离线执行：

```bash
reelvault backup export --data-dir /path/data --output /path/backup.zip
reelvault backup restore --archive /path/backup.zip --data-dir /path/data --replace
```

恢复后可通过 `REELVAULT_CONFIG_FILE=/path/data/restored-config.json reelvault` 启动。

## 常用环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `REELVAULT_DATA_DIR` | `./data`（Docker 为 `/data`） | 数据目录（`reelvault.db`、`library/`、`derived/`、`exports/`、`assets/`） |
| `REELVAULT_HOST` / `REELVAULT_PORT` | `0.0.0.0` / `34123` | 监听地址与端口 |
| `REELVAULT_LOCAL_NO_AUTH` | `false` | 严格回环单机免登录（仅允许 `127.0.0.1`/`::1` 且无代理转发头） |
| `REELVAULT_LOCAL_PLAYER` | 空 | 本机外部播放器命令（留空使用系统默认，如 `mpv`、`iina`、`vlc`） |
| `REELVAULT_STATIC_DIR` | 自动探测 | 前端静态文件目录（默认自动寻找二进制旁 `static/` 或 `frontend/dist/`） |
| `REELVAULT_ADMIN_USER` / `REELVAULT_ADMIN_PASSWORD` | 空 | 预置管理员账号（仅首次无账号时生效） |
| `REELVAULT_WORKERS` | `2` | 后台 FFmpeg 并发任务数 |
| `REELVAULT_ENCODER` | `auto` | 编码器：`auto` / `software` / `videotoolbox` / `qsv` / `vaapi` / `nvenc` |
| `REELVAULT_FFMPEG` / `REELVAULT_FFPROBE` | `ffmpeg` / `ffprobe` | FFmpeg 可执行文件路径 |
| `REELVAULT_IMPORT_DIR` | 空 | 可在设置页扫描导入的本地视频目录 |
| `REELVAULT_SECURE_COOKIES` | `false` | 经 HTTPS 反向代理部署时设为 `true` |

## 开发命令

```bash
make dev       # Rust 服务 (:34123) + Vite 前端热更新 (:5173)
make test      # cargo test + vitest
make lint      # cargo fmt --check + clippy (-D warnings) + oxlint + i18n:check + tsc
make build     # 前端构建 + Rust release 单文件二进制
make package   # 生成自包含发布压缩包 dist/reelvault-<version>.tar.gz
make docker    # 构建多阶段 Rust + React Docker 镜像
```

项目结构：

```
server/             # 纯 Rust 后端（axum 0.8 + tokio + rusqlite FTS5）
├── src/
│   ├── db/         # SQLite 0038 兼容 schema、4 个确定性 UDF、FTS5 trigram
│   ├── media/      # ffprobe、派生资源、HLS、原生帧时间戳解析、18 项 FFmpeg 编辑引擎
│   ├── jobs/       # 任务调度队列、SSE 推送、处理器
│   └── routes/     # REST API 与 SPA 静态资源服务
└── resources/fonts # 内置 Noto Sans CJK 字体（SIL OFL）
frontend/src/       # React + TypeScript + Mantine + Vidstack 前端
deploy/             # systemd / launchd / Windows / Caddy / Nginx 部署脚本
```
