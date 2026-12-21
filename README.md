# ReelVault

本分支仅使用本地媒体和随应用打包的资源。已移除在线更新、链接导入、视觉与语音模型、对象存储。已移除字幕播放、搜索和烧录功能，旧库的字幕文件和记录仍保留。旧库如有仅存于远端的原片，请在切换前用旧版本导出到本地并备份数据库。本版本不会下载或删除远端文件。

离线运行需预先安装 Python、uv、Node.js、FFmpeg 和 ffprobe。已有依赖时运行 `make build`，再运行 `cd backend && uv run --offline --frozen reelvault`。离线安装需预备与锁文件和平台匹配的 npm 和 uv 缓存。Docker 镜像构建及云端 CI 使用独立的构建环境。

个人自托管的视频库：在线播放、后台编辑、视频文件管理。基于 FastAPI + ffmpeg + React，单进程单端口，可直接部署在 Ubuntu，也可用 Docker 运行。



![视频库](docs/screenshots/library.jpg)

## 界面预览

| 播放页：播放器、进度条缩略图、视频信息 | 多片段剪辑：时间轴上高亮保留的片段 |
| --- | --- |
| ![播放页](docs/screenshots/player.jpg) | ![剪辑](docs/screenshots/editor-trim.jpg) |
| **合并多个视频：调整顺序、自动统一分辨率** | **压缩：编码、分辨率、画质与预估大小** |
| ![合并](docs/screenshots/editor-merge.jpg) | ![压缩](docs/screenshots/editor-compress.jpg) |
| **任务中心：后台 ffmpeg 任务实时进度** | **浅色主题 + 列表视图** |
| ![任务中心](docs/screenshots/jobs.jpg) | ![浅色列表](docs/screenshots/library-light.jpg) |
| **多设备登录管理** | **登录页：记住我 30 天免密** |
| ![设备管理](docs/screenshots/devices.png) | ![登录](docs/screenshots/login.png) |

## 功能

**播放**
- 浏览器在线播放，支持 HTTP Range 拖动、倍速、全屏、原生画中画、键盘快捷键
- A-B 区间循环、按账号记忆此浏览器的倍速/音量/静音与自动续播开关，文件夹与合集播放列表
- 进度条悬停缩略图（雪碧图 + WebVTT），均匀抽帧覆盖长视频、稀疏关键帧及不足一秒的短视频
- 视频库卡片悬停自动播放预览片段
- 按用户保存播放位置、播放次数和最近播放时间，支持续播
- MKV / AVI / HEVC 等格式提供兼容播放副本；大于 256 MiB 时按需生成，可清理缓存或改用 HLS（能无损封装时只做封装）

**编辑**（ffmpeg 后台任务，实时进度，可取消）
- 剪辑：保留一个或多个片段并拼接，支持「精确（重编码）」「智能（仅重编码切点附近）」和「快速（无损，按关键帧）」；智能模式切点精确到帧，完整的关键帧间隔直接复制，只用 libx264（匹配源档次与级别）重新编码切点到相邻关键帧之间的画面，音频整体重新编码，仅支持 8-bit 4:2:0 H.264 且无旋转标记的非隔行 SDR 视频，其他情况自动改为精确剪辑，并假定源为封闭 GOP；快速模式下多段先逐段流复制，再用 concat 分离器按各段时长无损拼接，吸附后相邻或重叠的片段自动合并，不保留字幕
- 剪辑时间轴在缩略图下方显示主音轨波形（入库或「重新生成缩略图」时用 `astats` 按约 1000 个窗口取峰值，存为派生文件 `waveform.json`）
- 编辑器 `,` / `.` 按实际帧时间戳逐帧定位，显示帧号与毫秒时间码；快速剪辑显示并记录吸附到关键帧的实际切点
- 编辑预设：保存、应用、修改与删除常用参数；视频库多选后可批量应用，每个视频一个任务
- 旋转 90° / 180° / 270°、水平/垂直翻转，播放器内实时预览；MP4/MOV 的纯旋转默认只改写显示方向矩阵（`-display_rotation`，需 FFmpeg 6.1+），直接复制原始流，几乎瞬间完成且无画质损失；翻转、其他容器、旧版 FFmpeg 或选择重新编码时按 CRF 重新编码
- 合并多个视频：格式一致时无损合并，否则自动统一分辨率/帧率/音频后重编码
- 压缩：H.264 / H.265、画质档位、目标分辨率、帧率上限，或按目标文件大小两遍编码；显示预估大小
- 混合编辑：在一个任务中组合截取、裁切、旋转/翻转、变速、静音与压缩，共用一次最终编码（目标大小为两遍编码）；支持保存预设、批量应用及另存/替换。处理顺序固定，裁切坐标基于旋转前的原始画面
- 封面：以任意时间点画面作为封面、上传图片作为封面、把封面写入 MP4 文件；未指定时不生成封面。编辑后的视频保留原视频封面：上传的图片原样沿用；选定的画面按剪辑、变速、合并换算到新时间点并从新视频重新截取，该画面被剪掉或时间线无法换算时不设置封面
- 裁切画面（预设比例）、变速、静音、提取音频（MP3/M4A）、格式转换（MP4/WebM/MKV）、任意时刻截图
- 压缩画质评估：压缩时可勾选「完成后评估画质」，输出与源（按输出尺寸、帧率缩放，HDR 先色调映射）逐帧比较，FFmpeg 编译了 libvmaf 时报告 VMAF（每 5 帧取样），否则报告 SSIM，分数显示在任务中
- 损坏检测与修复：入库后低优先级完整解码一次，详情页显示解码错误数与示例；可「尝试修复」，以 `-err_detect ignore_err -fflags +discardcorrupt` 丢弃损坏数据包并无损重新封装为新视频
- 裁切面板「自动检测黑边」与剪辑面板「剪除静音」作为后台任务运行（`POST /api/videos/{id}/crop-detect`、`POST /api/videos/{id}/silence`，结果在任务的 `params.result`），显示进度、可取消，长视频不再受请求超时限制；相同参数的未完成检测复用同一任务
- 详情页展示编辑链、源视频与完整参数，可用相同参数另存重新生成；清空任务不影响编辑记录
- 剪辑与合并提交前可按当前片段顺序连续预览，无需渲染；变速支持播放器实时预览
- 结果可另存为新视频，或替换原视频（原文件进入回收站，可恢复）

**文件管理**
- 分片断点续传上传、整个文件夹保留目录结构、粘贴视频；上传前选择目标文件夹与标签
- 手机底部导航、抽屉式编辑；触屏滑动快进/后退、双击暂停/播放、长按临时倍速
- PWA 安装到桌面/主屏幕，离线界面与已查看海报缓存，支持手动清理及退出清理
- 中文/英文界面切换，包含播放器、编辑工具、错误提示与离线页面，保留未保存输入
- 合集可排序与连续播放，一个视频可加入多个合集
- Shift 连选、Ctrl/⌘ 多选、框选、Esc 取消；拖到侧栏文件夹移动
- 多级文件夹、标签、FTS5 全文搜索与结果高亮、排序、网格/列表视图
- 标签管理：重命名、颜色、分组、合并及删除，保留视频文件；侧栏标签超过 16 个时按英文或拼音首字母（其他为 #）分组，标签区可收起；视频详情页的标签可直接跳转到同标签视频
- 智能文件夹：按账号保存组合筛选与排序，侧栏打开当前匹配结果
- 拍摄元数据：时间、设备、GPS、自定义字段及人工修订，编辑结果继承
- 重复视频检测：完整文件哈希、跨时间点抽帧相似候选、信息汇集及可恢复处理
- 自动分组：拍摄年/月、设备与竖屏/横屏/4K 的动态虚拟分类
- 高级筛选：时长、分辨率/方向、编码、大小、上传/拍摄日期、格式、标签和所在文件夹（含子文件夹），条件同步到 URL
- 搜索语法：标签、评分与时长条件可组合关键词，并保存为动态智能文件夹
- 拼音搜索：中文标题支持全拼、首字母、分音节与声调输入，保留原始标题
- 搜索建议：提示视频标题、标签与文件夹，按账号保存最近 20 条搜索
- 1～5 星评分与收藏，支持筛选与排序，筛选条件保存在 URL 中
- 批量移动 / 打标签 / 合并 / 删除，回收站
- 回收站默认保留 30 天，启动后及每小时清理过期视频；活跃任务使用的文件暂缓清理
- 手动扫描或自动监听服务器视频目录，稳定后复制入库，持久去重

**账号与登录**
- 单管理员账号；首次访问在浏览器中创建，或用环境变量预置
- 同一账号可在多台设备同时登录，设置页可查看/重命名/注销任一设备
- 「记住我」：30 天免密登录，使用中自动续期，令牌定期轮换（数据库只存哈希）
- 登录失败限流、HttpOnly + SameSite Cookie、CSRF 防护

软件仅面向个人管理，不提供多账号、角色权限或对外分享。升级执行迁移 `0035` 时会删除旧分享链接与访客授权，视频和合集保留；恢复旧备份也会执行该迁移。

## 快速开始

### Docker

请预先导入本分支构建的 `reelvault:dev` 镜像。启用 HTTPS 还需预先导入 `caddy:2`。

```bash
docker run --pull=never -d --name reelvault --restart unless-stopped \
  -p 34123:34123 -v $PWD/data:/data \
  reelvault:dev
```

或使用仓库中的 `docker-compose.yml`：

```bash
docker compose up -d
```

打开 `http://服务器IP:34123`，首次访问创建管理员账号。

#### HTTPS 与 HTTP/2（推荐）

浏览器只在 HTTPS 下使用 HTTP/2。直接访问 `http://…:34123` 时走 HTTP/1.1，每个地址最多 6 个连接，视频播放的分段请求和任务进度推送会占用其中几个，播放时切换页面容易排队卡顿。compose 内置可选的 [Caddy](https://caddyserver.com/docs/automatic-https) 前端，在 `.env` 中设置访问地址后启用：

```bash
# .env
REELVAULT_SITE=192.168.1.10        # 客户端访问用的单个地址：局域网 IP、主机名或公网域名
REELVAULT_SECURE_COOKIES=true
# REELVAULT_HTTPS_PORT=8443        # 443 被占用时改用其他端口

docker compose --profile https up -d
```

然后访问 `https://192.168.1.10`（改了端口则加上 `:8443`）。所有地址使用 Caddy 本地 CA 签发的证书，各设备信任一次根证书后即不再提示：

```bash
docker compose cp caddy:/data/caddy/pki/authorities/local/root.crt ./reelvault-root.crt
```

Windows 双击该文件 → 安装证书 → 本地计算机 → 「受信任的根证书颁发机构」；macOS 导入「钥匙串访问」并设为始终信任；iPhone/iPad 安装描述文件后在「设置 → 通用 → 关于本机 → 证书信任设置」中启用。根证书保存在 `caddy_data` 卷中，重建容器不会变化。启用 `REELVAULT_SECURE_COOKIES=true` 后请改用 HTTPS 地址登录。

#### 资源分配

编码任务会占满 CPU。任务子进程默认以较低优先级运行（`REELVAULT_JOB_NICE=10`），CPU 繁忙时播放和页面请求优先，空闲算力仍全部用于编码。每个 FFmpeg 本身会使用全部核心，4 核以下或内存较少的机器建议在网页「设置 → 任务并发」中设为 1（或在 `.env` 中设置 `REELVAULT_WORKERS=1`）。

原分辨率压缩时，VideoToolbox、NVENC 和 VAAPI 会优先尝试让解码后的帧直接进入硬件编码器。适用于单输入、无旋转、逐行、非全范围的 H.264 / HEVC 8-bit yuv420p SDR 素材，输出 H.264 或 HEVC，且无需额外视频滤镜。任务参数中的 `encoding.device_frames=true` 表示该路径执行成功。

设置 `REELVAULT_FFMPEG_HARDWARE_SCALE=true` 并重启后，单纯缩放也会尝试走硬件路径。不同缩放算法会影响输出画质和大小，建议用常用素材对比后再启用。设备或滤镜不可用时，自动重试原有硬件链路，再按原有策略回退。QSV、HDR、10-bit、限帧滤镜及复杂编辑沿用原处理流程。

需要进一步限制负载时，可设置 `REELVAULT_FFMPEG_THREADS=2`，向每个输入解码器、输出视频编码器和滤镜线程池传入线程预算（H.265 软件编码同时限制 x265 的线程池）；这是各线程池的限制，不是整个进程的 CPU 硬上限。`REELVAULT_FFMPEG_HARDWARE_WORKERS=1` 可限制同时执行的硬件编码任务，其余任务等待资源，等待期间仍可取消。上述环境变量修改后重启生效。

编辑结果在保存或替换原视频前，会检查轨道、有效尺寸、时长及首尾各最多两秒的解码；校验失败时保留原视频。此检查不等同于全片完整解码。动图 WebP 因部分 FFmpeg 构建无法解码动画，改为检查 RIFF、帧数据边界和动画时长。编码默认连续 600 秒无进展时停止并报告错误，暂停时间不计入；可用 `REELVAULT_FFMPEG_STALL_TIMEOUT` 调整，`0` 关闭。仅在结束时输出单帧的雪碧图、调色板等步骤不使用无进展判断，避免长视频正常解码被误判；仍可手动取消。媒体探测和输出解码采样各有 60 秒超时。

带 PQ／HLG 标记的 HDR 视频在重编码编辑、兼容播放副本、HLS、预览和缩略图中转换为 BT.709 SDR，采用 FFmpeg 的 [`zscale` 与 `tonemap`](https://ffmpeg.org/ffmpeg-filters.html#tonemap) 色调映射，需要 FFmpeg 编译了这两个滤镜。无损复制保留原始 HDR；色彩参数不同的视频不会自动无损合并。当前不提供保留 HDR 的重编码模式，也不承诺保留 Dolby Vision 动态元数据；缺少必要色彩信息或滤镜时会报告失败，原文件保留。

启动时依次试用 GPU 色调映射 `libplacebo`（Vulkan）、`tonemap_opencl`、`tonemap_vaapi`（使用 `REELVAULT_VAAPI_DEVICE`），对一帧合成 PQ 画面转换成功的第一个用于所有 HDR 转 SDR，均不可用时使用上述 CPU 的 zscale；设置页显示当前方式。杜比视界在详情页标注 Profile；Profile 5 没有 HDR10 基础层，只有 libplacebo 能按其元数据转换颜色，其他方式下重新编码会偏色，任务日志会提示，HEVC 原流播放与 HLS 原流复制也不用于这类视频。

Windows 的 Docker Desktop 在 WSL 2 虚拟机中运行容器，虚拟机默认最多使用一半内存。参考 [`deploy/windows/wslconfig.example`](deploy/windows/wslconfig.example) 按本机配置调整后复制为 `%UserProfile%\.wslconfig`，执行 `wsl --shutdown` 并重新启动 Docker Desktop 生效，说明见 [WSL 配置文档](https://learn.microsoft.com/windows/wsl/wsl-config)。数据目录放在 Windows 盘（如 `D:\...`）时，容器需跨文件系统读写，大文件处理和播放都会明显变慢；建议把项目放在 WSL 文件系统内（如 `\\wsl$\Ubuntu\home\<用户>\ReelVault`）。

v0.3.0 起默认端口由 8080 改为 34123。从旧版本升级的 Docker 部署需同步修改端口映射：改为 `-p 34123:34123`（compose 中 `"34123:34123"`）；若要保留原访问地址，可映射 `-p 8080:34123`，或设置 `REELVAULT_PORT=8080` 并保留 `-p 8080:8080`。Ubuntu 安装的环境文件已写明 `REELVAULT_PORT=8080`，升级后端口不变；macOS 重新执行 `install-launchd.sh` 后改用 34123。反向代理按实际端口配置。

### Ubuntu (22.04 / 24.04)

请预装 ffmpeg、ffprobe、Python 和 uv，预先准备 /opt/reelvault/.uv-cache 依赖缓存。在本地发布包目录运行：

```bash

sudo ./deploy/install.sh
```

安装脚本创建 `reelvault` 系统用户，把程序装到 `/opt/reelvault`，数据放在 `/var/lib/reelvault`，并注册 systemd 服务。再次运行同一脚本即可升级（配置与数据保留）。

```bash
sudo systemctl status reelvault
journalctl -u reelvault -f
sudo nano /etc/reelvault/reelvault.env && sudo systemctl restart reelvault
```

### macOS（源码编译运行）

适用于 Apple Silicon 与 Intel Mac。需要 [Homebrew](https://brew.sh)。

**1. 安装依赖**

```bash
brew install ffmpeg-full uv node git
```

若 Homebrew 提示尚未链接，可用 `brew link ffmpeg-full`；已链接旧版时先 `brew unlink ffmpeg`。也可设置 `REELVAULT_FFMPEG` / `REELVAULT_FFPROBE` 为其完整路径。

uv 会自动下载项目所需的 Python 3.12，无需单独安装 Python。

**2. 获取源码并编译**

```bash
cd ReelVault
make install   # 安装后端 (uv) 与前端 (npm) 依赖
make build     # 构建前端，输出到 backend/reelvault/static
```

**3. 运行**

```bash
cd backend
REELVAULT_DATA_DIR=~/ReelVault uv run --offline reelvault
```

打开 <http://localhost:34123>，首次访问创建管理员账号。同一局域网内的手机、平板可通过 `http://<Mac 的 IP>:34123` 访问（首次运行时 macOS 可能弹出防火墙提示，选择「允许」）。

**4. 后台常驻（可选）**

用 launchd 让 ReelVault 随登录启动、崩溃自动重启：

```bash
./deploy/macos/install-launchd.sh            # 数据目录默认 ~/ReelVault
./deploy/macos/install-launchd.sh ~/Movies/ReelVault   # 或指定数据目录
tail -f ~/ReelVault/reelvault.log            # 查看日志
./deploy/macos/install-launchd.sh --uninstall  # 卸载
```


> 也可以在 Docker Desktop 中直接使用上面的 Docker 方式运行，镜像同时提供 arm64 与 amd64。

建议放在支持 HTTP/2 的 HTTPS 反向代理之后，参考 [`deploy/nginx.conf.example`](deploy/nginx.conf.example)，并设置 `REELVAULT_SECURE_COOKIES=true`；Docker 部署可直接使用上文的 Caddy 前端。

### Windows（原生运行）

直接读写 NTFS，没有 Docker 跨文件系统挂载的开销，也可直接使用 NVENC/QSV 硬件编码。适用于 Windows 10/11；原生运行支持较新。

**1. 安装依赖**（PowerShell，装完重新打开终端）

```powershell
winget install --id astral-sh.uv -e
winget install --id Gyan.FFmpeg -e
winget install --id Rustlang.Rustup -e
winget install --id Microsoft.VisualStudio.2022.BuildTools -e --interactive
```

在 Visual Studio 安装器中勾选「使用 C++ 的桌面开发」（含 MSVC 和 Windows SDK）。重新打开 PowerShell，运行 `cargo --version` 和 `rustc --version` 确认工具可用。首次启动时 uv 自动编译并缓存 Rust 时间戳解析器。启动脚本会先试运行解析器，失败时显示修复步骤并停止启动。HTTP 服务仍由 Python 提供，日志出现 `Rust timing parser enabled` 表示加速已启用。

**2. 获取程序**：使用本分支打包的 `reelvault-<版本>.tar.gz`（已包含构建好的前端，无需 Node.js）并解压。启动脚本从 v0.3.1 之后的版本开始包含在发布包中：

```powershell
tar -xzf reelvault-<版本>.tar.gz
cd reelvault-<版本>
```

也可使用源码：`git clone` 后在 `frontend` 目录执行 `npm ci --offline --no-audit; npm run build`。

**3. 运行**

```powershell
.\deploy\windows\start.cmd -DataDir D:\ReelVault           # 前台运行，Ctrl+C 停止
.\deploy\windows\start.cmd -Install -DataDir D:\ReelVault  # 注册为登录后自动启动的后台任务
.\deploy\windows\start.cmd -Uninstall                      # 停止并删除后台任务
```

默认数据目录为 `%USERPROFILE%\ReelVault`，端口 34123（`-Port` 修改）。启动前须准备 Python、uv 依赖缓存和 Rust 编译缓存；Windows 防火墙询问 python.exe 时允许「专用网络」，局域网设备即可通过 `http://<电脑 IP>:34123` 访问。后台任务日志在数据目录的 `reelvault.log`，崩溃后 5 秒自动重启。其他环境变量写在数据目录的 `reelvault.env` 中，每行一个 `NAME=value`（如 `REELVAULT_WORKERS=1`）。后台任务不继承终端里临时修改的 PATH，若 uv 或 ffmpeg 不在系统 PATH 中，请在该文件中设置 `REELVAULT_UV`、`REELVAULT_FFMPEG`、`REELVAULT_FFPROBE` 为完整路径。

**Defender 排除**：实时防护会逐个扫描写入的大视频文件，明显拖慢编辑保存。可在管理员 PowerShell 中排除数据目录（只排除你信任的目录）：

```powershell
Add-MpPreference -ExclusionPath D:\ReelVault
```


## 配置

所有配置通过环境变量（或 `.env` 文件）设置：

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `REELVAULT_DATA_DIR` | `./data`（Docker 为 `/data`） | 数据目录：视频、缩略图、数据库 |
| `REELVAULT_HOST` / `REELVAULT_PORT` | `0.0.0.0` / `34123` | 监听地址 |
| `REELVAULT_ADMIN_USER` / `REELVAULT_ADMIN_PASSWORD` | 空 | 预置管理员账号（仅在尚无账号时生效） |
| `REELVAULT_WORKERS` | `2` | 任务并发数，1–32；网页保存的设置优先 |
| `REELVAULT_JOB_NICE` | `10` | 任务子进程（ffmpeg）的 CPU 优先级降级值，0–19，`0` 关闭；Windows 原生运行时使用「低于正常」优先级 |
| `REELVAULT_PREBUILD_TIMING` | `false` | 入库后的低优先级完整性检查通过时预建帧索引。会额外扫描视频，适合常剪辑的素材库。达到 65,536 帧时，除 JSON 外还会生成每帧约 8 字节的窗口缓存。 |
| `REELVAULT_INTEGRITY_CHECK` | `true` | 入库后以最低优先级完整解码一次（`-v error -f null -`）并记录解码错误；`false` 关闭，仍可在详情页手动检查 |
| `REELVAULT_DEINTERLACE_MODE` | `frame` | 隔行源重编码时的去隔行方式：`frame` 每帧输出一帧（保持帧率）；`field` 每场输出一帧（`bwdif=send_field`，帧率翻倍，动作更流畅，文件更大），合并、转场、片段效果、HLS 与最高帧率限制随之使用翻倍后的帧率 |
| `REELVAULT_FFMPEG_THREADS` | `0` | FFmpeg 编解码与滤镜线程预算，0–256；`0` 由 FFmpeg 自动选择，不是进程 CPU 硬上限 |
| `REELVAULT_EDIT_PRIORITY` | `true` | 编辑任务运行时暂缓目录监控、入库和派生文件生成，暂停完整性检查、缩略图及媒体探测。正在进行的入库编码阶段会先完成。最后一个编辑任务结束或手动暂停后恢复后台工作，保留手动暂停状态。 |
| `REELVAULT_FFMPEG_HARDWARE_SCALE` | `false` | 普通压缩允许硬件缩放，降低 CPU 占用，可能改变画质与文件大小 |
| `REELVAULT_FFMPEG_HARDWARE_WORKERS` | `2` | 硬件编码并发上限，1–32，同时受总任务并发限制 |
| `REELVAULT_FFMPEG_STALL_TIMEOUT` | `600` | FFmpeg 连续无进展超时秒数，0–86400；暂停不计时，单帧扫描步骤除外，`0` 关闭 |
| `REELVAULT_TRASH_RETENTION_DAYS` | `30` | 回收站自动彻底删除的保留天数；`0` 禁用，修改后重启生效 |
| `REELVAULT_REMEMBER_DAYS` | `30` | 「记住我」有效天数（滑动续期） |
| `REELVAULT_SESSION_IDLE_HOURS` | `12` | 未勾选「记住我」时的闲置过期时间 |
| `REELVAULT_TOKEN_ROTATE_DAYS` | `7` | 长期令牌轮换周期 |
| `REELVAULT_SECURE_COOKIES` | `false` | HTTPS 部署时设为 `true` |
| `REELVAULT_LOGIN_MAX_FAILURES` / `REELVAULT_LOGIN_LOCK_MINUTES` | `5` / `5` | 登录失败锁定策略 |
| `REELVAULT_IMPORT_DIR` | 空 | 可在设置页扫描导入的视频目录 |
| `REELVAULT_CONFIG_FILE` | 未设置 | 从备份恢复的 JSON 配置文件；环境变量与 `.env` 优先 |
| `REELVAULT_FFMPEG` / `REELVAULT_FFPROBE` | `ffmpeg` / `ffprobe` | ffmpeg 可执行文件路径 |
| `REELVAULT_ENCODER` | `auto` | 初始编码器：`software` / `auto` / `videotoolbox` / `qsv` / `vaapi` / `nvenc`；设置页保存的选择优先，重启后保留 |
| `REELVAULT_VAAPI_DEVICE` | `/dev/dri/renderD128` | VAAPI 渲染设备路径 |
| `REELVAULT_AUDIO_UPLOAD_MAX_MB` | `128` | 单个音频素材的上传上限（MiB） |

### 硬件编码

在「设置 → 编码加速」选择软件编码、自动选择（默认）或指定硬件。启动时通过 `ffmpeg -encoders` 探测已编译的 H.264/H.265/AV1 编码器，随后在后台用每个已编译的硬件编码器试编码几帧合成画面，检测设备与驱动是否可用，界面展示检测和最近任务的结果。Windows 上的 FFmpeg 虽然编译了 VAAPI，但没有对应设备，因此标为当前平台不支持。自动模式依次尝试 VideoToolbox、QSV、VAAPI、NVENC，跳过启动检测失败的编码器，全部失败后从头使用软件编码；手动指定的硬件即使检测失败也会尝试，成功后自动模式会重新使用它。指定硬件失败时直接回退。H.264 回退到 libx264，H.265 回退到 libx265，AV1 回退到 libsvtav1（VideoToolbox 没有 AV1 编码器，AV1 压缩在 Mac 上始终使用软件编码），任务详情显示实际编码器与回退原因。取消任务不会触发重试。

编辑输出、入库预览、兼容播放副本和 HLS 均使用所选编码器。使用 VideoToolbox、NVENC、VAAPI 时同时启用对应的硬件解码（`-hwaccel videotoolbox` / `cuda` / `vaapi`），符合条件的压缩直接使用硬件帧，其他操作回到内存执行现有滤镜；QSV 仅硬件编码。不支持硬件解码的格式和图片、合成输入自动使用软件解码；硬件解码初始化失败时，先保留同一硬件编码器、改用软件解码重试，再尝试下一项或回退软件编码。任务详情会显示实际使用的硬件解码器。硬件的质量参数只近似映射软件 CRF，画质与文件大小可能不同；目标大小压缩选用硬件时改为单遍 VBR（NVENC 加 `-multipass fullres`），完成后检查文件大小：超出目标 8% 以上时按实际比例降低码率重编码一次，仍超出则回退到软件两遍编码，任务详情记录硬件遍数；无损剪辑、封装转换等直接复制原流。编码器选项参考 [FFmpeg 编码器文档](https://ffmpeg.org/ffmpeg-codecs.html)。

容器部署还需要映射对应 GPU 设备并提供驱动；仅选择硬件不能让容器获得 GPU。VAAPI 需要可访问配置的渲染设备，NVENC 需要 NVIDIA 驱动及容器 GPU 支持。本项目已在 macOS 实机验证 VideoToolbox，并在 Windows / RTX 3060 Ti 验证 NVENC 的 H.264/H.265 压缩、旋转和重编码合并；QSV、VAAPI 仍需对应硬件验证。

直传和缩放对照测试从 backend 目录执行 `.venv/bin/python -m benchmarks.device_frames nvenc`，也支持 `vaapi`、`videotoolbox` 或 `qsv`。Linux 可用 `--device /dev/dri/renderD129` 指定渲染节点。测试在临时目录生成 720p 素材，交替执行三轮原分辨率和 360p 压缩，输出 JSON，包含墙钟时间、FFmpeg CPU 时间、体积和 SSIM。硬件路径失败会返回非零退出码。QSV 初始化和设备缩放仅在对照工具中实验，生产环境保留原有编码及软件回退。

实机验证须在目标 GPU 主机的源码目录执行，安装 FFmpeg、FFprobe 和后端开发依赖（`cd backend && uv sync --frozen`）。分别选择对应家族运行：

```bash
cd backend
REELVAULT_TEST_HARDWARE=qsv uv run --frozen pytest -v tests/test_encoding.py --junitxml=/tmp/reelvault-qsv.xml
REELVAULT_TEST_HARDWARE=vaapi REELVAULT_TEST_VAAPI_DEVICE=/dev/dri/renderD128 uv run --frozen pytest -v tests/test_encoding.py --junitxml=/tmp/reelvault-vaapi.xml
REELVAULT_TEST_HARDWARE=nvenc uv run --frozen pytest -v tests/test_encoding.py --junitxml=/tmp/reelvault-nvenc.xml
```

Windows 可使用独立入口，避免应用服务器的 Unix 依赖。该入口与上述 pytest 共用四项验证函数，只需 Pydantic、FFmpeg 和 FFprobe；报告包含实际编码器、媒体信息、完整解码结果及失败原因，任何回退或检查失败都会返回非零退出码：

```powershell
cd backend
uv run --no-project --with pydantic python -m reelvault.media.hardware_check nvenc --report ../validation/hardware-nvenc-windows.json
uv run --no-project --with pydantic python -m reelvault.media.hardware_check qsv --report ../validation/hardware-qsv-windows.json
```

Linux 也可使用该入口，将家族改为 `vaapi`，并通过 `--device /dev/dri/renderD128` 指定渲染设备。报告应另记录 GPU 型号、驱动版本和源码提交；本轮实机报告保存在 `validation/`。

每个家族的四项实机用例覆盖 H.264/H.265 压缩、旋转滤镜和重编码合并（复杂滤镜与音轨映射）；另设 `REELVAULT_TEST_HARDWARE_AV1=1` 时加测硬件 AV1 压缩（很多 GPU 不支持 AV1 编码，`hardware_check` 报告中该项只记录、不计入总结果）。测试要求实际使用指定编码器且无软件回退，检查编码、尺寸、音轨和时长，再完整解码输出音视频；未编译编码器、驱动不可用或不支持 H.265 都会失败。VAAPI 设备路径可按主机调整；macOS 使用 `REELVAULT_TEST_HARDWARE=videotoolbox`。不设置该变量时实机用例跳过，常规 CI 不能证明 GPU 验证完成。保留测试报告并记录提交号、GPU 型号、驱动和 `ffmpeg -version`，三种剩余家族均通过后才能勾选 TODO。

### 任务控制

「任务中心」支持低、普通、高三档优先级，按优先级及提交时间调度；仅尚未启动的任务可调整，不中断正在执行的任务。涉及相同源视频的任务串行处理，独立视频仍可并行，编辑提交提示已有未结束任务。

排队任务可暂停，继续后重新参与调度。运行中的任务在 macOS/Linux 上暂停当前 ffmpeg/ffprobe 进程，继续时保留进程及进度；暂停仍占用工作槽位并保护源文件，可直接取消。服务重启后，未启动的暂停任务保持暂停，运行中（含暂停）的中断任务标记失败；从备份恢复的未完成任务也标记失败，避免自动重复编辑。

失败任务可重试为新任务，保留原失败记录及优先级。已有未结束的重试时拒绝重复请求；源视频已删除或任务已经保存输出时拒绝重试。历史重放与回收站入库任务保留其读取已删除源视频的规则。编辑重试重新读取源视频，另存或替换行为沿用原参数。

剩余时间根据执行期间的进度速率估算，至少积累 3 秒及 1% 进度后显示，不包含排队等待；暂停/继续、进度回退后重新估算。多阶段处理和硬件回退可能导致估算变化。

### 音频处理

在视频详情的「更多 → 音频」中调整原声音量（-60～+24 dB）、响度标准化及淡入淡出，或上传 MP3/WAV/M4A/FLAC 等素材替换音轨、混入背景音乐。原声与素材可分别调音量，素材可延迟进入并循环；不循环时短音频结束后补静音，视频时长保持不变。没有原音轨的视频也可添加音乐。

画面流复制，音频输出 AAC 立体声 48 kHz；WebM 输入改为 MKV 封装以容纳 AAC。标准化在混音后通过单遍动态 `loudnorm` 应用，默认目标 -16 LUFS、真峰值 -1.5 dBTP，随后应用淡入淡出和峰值限制。淡入淡出会改变最终平均响度，增益过大时限制器可能降低音量；参考 [FFmpeg 音频滤镜文档](https://ffmpeg.org/ffmpeg-filters.html#loudnorm)。素材可单独试听，主播放器仍播放原视频。

素材持久保存在 `assets/`，可用于预设、批处理及编辑历史重放；被任务、历史（包括回收站视频）或预设引用时不能删除。编辑、重放及恢复时校验素材摘要，文件缺失或变化时拒绝使用。备份 ZIP 只保存素材元数据，完整备份必须另外复制 `assets/`。

数据目录结构：

```
data/
├── reelvault.db        # SQLite 数据库
├── library/            # 视频文件
├── derived/<id>/       # 封面、预览片段、缩略图雪碧图、可播放副本
├── exports/            # 提取的音频等导出文件
├── assets/             # 上传的音频等编辑素材
└── tmp/                # 分片上传与任务临时文件
```

### 水印与文字

在详情页「更多 → 水印」选择图片或文字叠加。图片支持静态 PNG/JPEG/WebP（最大 10 MiB、4096×4096），解码并保存为 PNG，保留透明通道。图片宽度按视频宽度百分比设置，保持比例并限制在画面内，不透明度与图片原有 alpha 相乘。

可选择四角、居中或自定义位置；自定义水平/垂直百分比基于剩余可用空间，0%/100% 对应两端。文字支持繁简中文、英文、换行，设置字号、颜色、描边和底框；内置 Noto Sans CJK 字体及其 [SIL OFL 许可证](backend/reelvault/resources/fonts/OFL.txt)，无需系统安装中文字体。浏览器按需加载同一字体，封面预览用于检查位置与比例，最终排版以 FFmpeg 输出为准。

水印永久叠加到输出画面，重新编码为 H.264/MP4，支持编码加速、编辑预设、批处理和历史重放。图片素材在 `assets/` 内保存并校验摘要，被任务、预设或编辑历史引用时不能删除；完整备份请复制 `assets/`。文字通过 UTF-8 文件交给 `drawtext`，百分号、引号与表达式均按原文字面显示。FFmpeg 需包含 `drawtext`、FreeType 和 HarfBuzz（`ffmpeg -hide_banner -h filter=drawtext` 检查），macOS 使用前述 `ffmpeg-full`。

### GIF / WebP 动图导出

在详情页「更多 → 动图」选取开始/结束时间，或把播放器当前位置设为片段端点。可预览原始片段，设置输出宽度（16–1920 像素）、帧率（1–60 fps）、循环播放和文件名称。输出保持显示比例，包括非方形像素的源视频；GIF/WebP 没有声音，生成后到任务中心下载。

GIF 先对整个片段运行 `palettegen` 生成调色板，再通过 `paletteuse` 生成动图，支持颜色数与抖色方式。GIF 帧间隔以百分之一秒记录，部分帧率会产生舍入。WebP 支持有损画质或无损编码，无损模式的 quality 参数调节压缩力度。长片段、高帧率和大尺寸会显著增加时间与文件体积。滤镜说明见 [FFmpeg 调色板文档](https://ffmpeg.org/ffmpeg-filters.html#palettegen)，WebP 参数见 [FFmpeg libwebp 文档](https://ffmpeg.org/ffmpeg-codecs.html#libwebp)。

参数可保存为预设并批量导出，每个源视频生成一个独立任务和下载文件；不替换原视频。批处理片段结束时间超过视频时长时裁到结尾，开始时间超出时长的任务失败。任务记录实际片段范围，支持失败重试；导出文件保存在 `exports/`，清空已完成任务时会删除对应文件。

### 合并转场

合并面板可选择交叉淡化、淡至黑/白、左右擦除或滑动、溶解、圆形展开。启用转场时重新编码，相邻片段按指定时长重叠；输出时长为所有片段总时长减去每处重叠。转场时长须短于每段视频，中间片段至少为转场时长的两倍，避免两处衔接超出同一片段。

画面统一尺寸、显示比例、帧率与时间基准；不同画面比例使用黑边填充，非方形像素按显示比例缩放。音轨统一为 48 kHz 立体声并交叉淡化，短音轨补静音，无音轨片段补静音；全部无音轨时保持无声。保留源音轨相对起始时间的延迟。渲染使用 [FFmpeg xfade](https://ffmpeg.org/ffmpeg-filters.html#xfade) 与 [acrossfade](https://ffmpeg.org/ffmpeg-filters.html#acrossfade)。

原始片段预览按顺序播放，不模拟转场和尺寸变化；实际转场效果在生成结果中查看。任务与编辑链保存转场类型和时长，可用相同参数重新生成。未开启转场时保留原有自动/无损/重新编码合并方式。

可变帧率（VFR，`r_frame_rate` 与 `avg_frame_rate` 相差超过 1%）在详情页帧率后标注，并记录标称帧率。重新编码合并、转场合并与片段效果统一输出恒定帧率（`fps` 滤镜加 `-fps_mode cfr`）：默认帧率取首个视频的标称帧率而非平均帧率（标称值异常大时取最接近的常用帧率）；重新编码合并把每个源的视频与音频都补齐或截到该源时长，视频轨比音轨短的源不会使后续片段音画错位。

### 画面调整

在详情页「更多 → 画面调整」设置亮度（-1–1）、对比度与饱和度（0–3），默认值分别为 0、1、1。可上传 UTF-8 `.cube` 调色文件（最大 20 MiB）：支持单独的 1D 表（2–65536）或 3D 表（2–64），包括 DOMAIN_MIN/MAX 输入范围；不接受组合表。1D 使用三次插值，3D 使用四面体插值。上传时检查数据行数、有限数值和本机 FFmpeg 解码能力。

降噪强度 0–20，0 为关闭，使用 `hqdn3d` 时空降噪。防抖先由 `vidstabdetect` 分析完整视频，再用 `vidstabtransform` 平滑运动；可调整抖动强度、分析精度、平滑窗口和额外放大，默认自动放大以减少黑边。自动放大关闭后可能出现边缘黑区；移动物体、快速摇镜或纹理很少的画面可能降低防抖效果。

依次执行防抖、降噪、基础调色与 LUT，输出重新编码的 H.264/MP4，保留音轨和时长。播放器显示原视频，效果在生成结果中检查。参数支持预设、批处理、历史重放和公共硬件编码适配。LUT 永久保存在 `assets/` 并校验摘要，仍被引用时不能删除；完整备份须复制 `assets/`。

FFmpeg 需包含 `eq`、`lut1d`、`lut3d`、`hqdn3d`、`vidstabdetect` 和 `vidstabtransform`。macOS 使用前述 `ffmpeg-full`；其他自定义 FFmpeg 构建需启用 libvidstab。可用 `ffmpeg -hide_banner -h filter=vidstabdetect` 检查。滤镜参数见 [FFmpeg 文档](https://ffmpeg.org/ffmpeg-filters.html#vidstabtransform)。

### 片段级效果

在详情页「更多 → 片段效果」选择倒放、插入定格或局部慢动作。可输入时间码或用播放器当前位置设点；区间前后的内容保留。倒放同时反转选中区间内的画面和声音。定格在指定位置插入静止画面与等长静音，然后从原位置继续播放；定格时长为 0.04–3600 秒。局部慢动作支持 0.1–小于 1 倍速，声音保留音调，画面重复原帧，不生成运动插值帧。

时间按源帧率对齐，超出视频时长的区间结尾裁至结尾；短于一帧或起点超出视频的请求失败。输出统一为恒定帧率并记录实际区间与时长；定格时长和慢动作输出也按整帧对齐，误差通常不超过一帧。可选择 CRF、另存/替换、保存预设、批处理和编辑链重放；播放器显示原视频，效果在结果中检查。

使用 FFV1/PCM 无损临时文件再合并编码为 H.264/AAC MP4（音轨为 48 kHz 立体声），避免片段间重复有损编码。倒放分块并从后向前衔接，按画面尺寸和音频估算每块约 128 MiB 的原始帧缓存预算；解码、编码和滤镜另需内存。临时文件包含标准化源及分段结果，可能远大于原视频，长片段/高分辨率需充足临时磁盘空间，完成或取消后自动清理。参考 [FFmpeg reverse 文档](https://ffmpeg.org/ffmpeg-filters.html#reverse) 与 [atempo 文档](https://ffmpeg.org/ffmpeg-filters.html#atempo)。

### 画中画与分屏拼接

在详情页「更多 → 拼接」添加已就绪的视频并调整顺序。画中画使用两个输入，第一个为主画面；横排、竖排和网格支持 2–9 个输入，网格可设 1–3 列。当前视频须保留在输入中，结果另存为新视频。封面预览展示布局、大小、位置和透明度，播放器播放原视频；输出生成后可播放检查。

画布宽高须为偶数，默认 1280×720、30 fps，可设置 CRF、留边颜色及完整显示或填满裁切。按显示宽高比适配，支持非方形像素。画中画大小同时按画布宽高缩放（5%–80%），水平/垂直位置 0%–100% 表示剩余空间的两端，可设置不透明度。网格空格及偶数格子分配后的余边使用留边颜色。

输出时长可选第一个、最长或最短输入。每个输入从自身时间轴开头播放，保留音视频相对起始延迟；短画面延续末帧，短音轨补静音，长输入裁到输出结尾。声音可用任一输入音轨、混合全部有声输入或无声；混音按有声输入数平均，输出 AAC 48 kHz 立体声。选择无音轨输入时输出无声。

使用 overlay/xstack 重新编码为 H.264 MP4，接入公共硬件编码适配。任务与编辑链保存全部输入顺序、参数及实际布局，支持失败重试和历史重放。此操作涉及多个输入，不适用于每视频独立批处理与编辑预设。参考 [FFmpeg overlay 文档](https://ffmpeg.org/ffmpeg-filters.html#overlay) 与 [xstack 文档](https://ffmpeg.org/ffmpeg-filters.html#xstack)。

### 书签与章节

详情页「书签与章节」可输入毫秒时间码，或使用当前播放时间，保存标题、备注与标记类型。支持修改时间/标题/备注、删除和列表跳转；每个用户对每个视频最多保存 1000 个书签与手动章节，列表每页 20 个。标题最多 128 字符，备注最多 2000 字符。普通书签可设在结尾，章节必须在结尾之前。

播放器原有进度条上显示紫色圆形书签与青色方形章节，可点击或用 Tab 聚焦后按 Enter 跳转；悬停显示时间、标题和备注。场景检测的自动章节同样显示在进度条与播放器 Chapters 菜单中，手动章节名称优先于相同时间的自动章节；只有手动章节时，从开头到第一个章节之间显示「开头」。只添加普通书签不会生成章节。

文件自带的章节（MP4/MKV 等容器章节，入库时随 `ffprobe -show_chapters` 读取，旧视频首次打开书签面板时补读）同样显示在章节菜单中，优先级介于场景章节与手动章节之间；面板可将它们「导入为可编辑章节」，已有同一时间手动章节的跳过。

编辑输出写入章节：提交编辑时记录当前用户的手动章节与有效的场景章节，任务执行时与源文件章节合并，并按编辑换算时间后用 ffmetadata 写入 MP4/MOV/MKV/WebM 输出——剪辑（多段时只保留落在片段内的部分，被剪掉区间隔开的同一章节合并）、变速、混合编辑的截取与变速、无转场合并（无章节的源以视频标题作为一个章节）分别换算；旋转、裁切、压缩、调色、水印、音频处理等不改时间轴的编辑原样保留；转场合并、片段效果、画中画、动图与提取音频不写章节。没有任何章节时输出不带章节，避免沿用源文件未换算的章节。历史重新生成不包含章节。

书签与手动章节按用户隔离，保存于数据库（迁移 `0014`），数据库备份包含其时间和备注。源文件名称、大小或修改时间变化后旧书签保留在列表中，但不再提供跳转与进度条标记；调整时间并保存可重新用于当前视频。修改海报不会使个人书签失效。移至回收站后保留，恢复后继续使用；永久删除视频时级联删除书签。

### 场景检测与自动章节

在详情页「剪辑」展开「场景检测与自动章节」，设置变化阈值（0.01–1，默认 0.4）和最小间隔（0.05–600 秒，默认 1 秒），点击「检测镜头切换」。使用 FFmpeg `select=gt(scene,阈值)` 分析原视频；阈值越低越敏感，最小间隔过滤密集切点及过短的首尾章节。闪光、运动和渐变可能影响结果，需要人工检查；检测本身不改写视频。

结果显示切点时间与变化分数，并将从 0 到结尾的区间列为自动章节。可点击章节跳转，选择一个章节作为剪辑片段，将切点设为当前片段起点/终点，或按全部章节设置多段剪辑。超过 50 个章节时需逐个选择，以遵守剪辑任务的片段数量限制；列表每页显示 20 个章节。快速剪辑仍按关键帧吸附，精确剪辑使用检测时间点。

检测是后台任务，支持任务中心的暂停、继续、取消及失败重试；同一源视频与编辑任务串行。结果保存在数据库中（迁移 `0013`），清理任务记录不会删除章节，数据库备份包含检测结果。视频资源版本、源文件大小或修改时间变化后旧结果不再使用，需重新检测；排队或检测过程中发生变化时任务拒绝保存结果。只保存最近一次成功分析，取消/失败保留已有结果，超过 10000 个有效切点时要求提高阈值或最小间隔。参考 [FFmpeg select 文档](https://ffmpeg.org/ffmpeg-filters.html#select_002c-aselect)。

## 开发

需要 Python 3.12（由 uv 自动管理）、Node.js 22+、ffmpeg。macOS 下用 `brew install ffmpeg-full uv node` 安装。

```bash
make install   # 安装前后端依赖
make dev       # 后端 :34123 + Vite 开发服务器 :5173（代理 /api，前端热更新）
make test      # pytest + vitest
make lint      # ruff、mypy、oxlint、tsc
make build     # 构建前端并拷贝到 backend/reelvault/static
make package   # 生成 Ubuntu 发布包 dist/reelvault-<version>.tar.gz
make docker    # 构建 Docker 镜像
```

项目结构：

```
backend/reelvault/
├── api/            # REST 接口：auth、videos、folders、jobs、system
├── media/          # ffprobe 解析、派生资源生成、编辑操作的 ffmpeg 命令
├── jobs/           # 后台任务队列与处理器（进度通过 SSE 推送）
├── migrations/     # Alembic 数据库迁移（启动时自动执行）
└── auth.py         # 密码哈希、多设备会话、记住我、令牌轮换
frontend/src/
├── pages/          # 视频库、播放/编辑、任务中心、回收站、设置
├── editor/         # 剪辑、旋转、合并、压缩、封面等编辑面板
└── lib/            # API 客户端、分片上传、任务事件
```

### API 错误契约

API 错误保留原有 HTTP 状态与 `detail`，另外返回稳定的 `code` 和 `params`：例如视频不存在返回 `{"detail":"视频不存在","code":"video_not_found","params":{}}`。动态数量、限制及上传恢复位置使用参数返回，上传偏移冲突的旧 `detail.received` 同时保留。表单校验返回 `validation_error`，参数中包含字段位置与 Pydantic 校验类型；框架 404/405、CSRF 与意外服务器错误也提供错误码。客户端可按错误码本地化，不需要解析服务端中文文案；既有诊断详情仍可用于排查。前端错误目录位于 `frontend/src/locales/api-errors.json`。

## 发布

PR 和推送到 main 或 refactor 分支时，按变更路径运行只读检查。后端覆盖 Python、FFmpeg 和 Rust 扩展，前端覆盖类型、翻译、单测与构建。推送标签不会自动发布版本、上传镜像或清理测试镜像。可在本地执行 `make package` 生成 Ubuntu 安装包和校验文件，执行 `make docker` 构建本地镜像。

工作流进入默认分支后，使用 Actions 的 **Manual release**。选择 main，保留 `publish=false` 可演练打包、应用双架构镜像和集成检查，临时产物保留 3 天。正式发布时选择已合入 main 的版本标签并勾选 `publish`。标签须对应后端两处版本号，例如 `v0.3.2` 或 `v0.3.2-rc.1`。

仅发布作业拥有仓库和镜像写权限。它在 `release` 环境中复核校验和，推送经过验证的 OCI 镜像并创建含安装包及 SHA256 文件的 Release。稳定版再更新次版本和 latest 标签，预发布版只推送完整版本号。回滚时可将容器固定到上一稳定版本号，

## 集成测试与性能复测

在 Actions 的 **Integration and compatibility** 中可手动运行完整兼容性测试。工作流进入默认分支后，每周一 03:17 UTC 执行一次。覆盖浏览器编辑与播放、Windows 启动、Docker 和 HEVC 播放。测试镜像只在临时运行器本地加载。

**Fixed-machine media benchmarks** 仅从 main 手动运行。固定 Linux 或 macOS 运行器使用 `reelvault-benchmark` 标签，需要 Rust、FFmpeg 和 Python 3.12，原始 JSON 保存 60 天。尚未配置该运行器时，可在开发机执行 `make native-test`，再从 backend 目录依次执行 `.venv/bin/python -m benchmarks.edit_load`、`.venv/bin/python -m benchmarks.trim_cases` 和 `.venv/bin/python -m benchmarks.library_api`。使用独立临时视频库，比较同一台机器、相同 FFmpeg 版本下的结果。

## 同机播放与跳转测试

播放器会立即响应首次点击和已缓冲区跳转。对连续点击的未缓冲位置，播放器在最后一次点击后等待 110 毫秒再提交目标。拖动期间只更新预览，松开时立即跳转。

视频详情页的原始播放优先使用 Rust。Python 验证登录和文件权限，Rust 直接处理浏览器的 Range 请求。首次申请播放时，日志会显示 `本地媒体服务已就绪` 和监听地址。未安装扩展、授权失败或播放地址无法加载时，播放器会回退到 FastAPI 的 `/stream`，日志中会有 `使用标准流媒体回退` 及具体原因。HLS、下载和其他 API 保持原有路径。设置 `REELVAULT_LOCAL_MEDIA=false` 并重启可关闭 Rust 播放。

- 本机 HTTP 使用 `make native` 安装或更新扩展并重启后端。默认只监听回环地址的随机端口。
- 可信局域网 HTTP 直连需要设置 `REELVAULT_MEDIA_LAN=true` 和 `REELVAULT_MEDIA_PORT=34124`。Rust 将监听所有 IPv4 接口，请仅向可信网络开放该端口。浏览器必须能通过网页所在主机的同一端口号 34124 访问 Rust。
- HTTPS 使用 `REELVAULT_MEDIA_PROXY=true` 和 `REELVAULT_MEDIA_PORT=34124`。按 `deploy/nginx.conf.example` 将同源 `/_media/` 转发给 Rust，保留网页的 Host 和端口。代理和后端在同一台机器上时无需启用 LAN。请关闭播放地址的访问日志。
- Docker Compose 已包含扩展和以上配置。HTTP 使用 34124，HTTPS 通过 Caddy 内网转发。仅使用 HTTPS 时可删除 Compose 的 `34124:34124` 宿主机映射。固定媒体端口仅供一个后端进程使用。

后端验证登录和来源后签发只对应单个已打开文件的播放地址。地址在闲置 10 分钟后失效，能访问媒体端口并持有地址的程序在有效期内可能读取该文件，请勿分享或记录地址。每个地址保留最多两个并行传输，新的读取会中断更早的传输。开放式 Range 每次最多返回 8 MiB。Linux 和 macOS 优先使用 sendfile，其他支持的平台使用分块读写。

启用指标采集后，可通过现有的 `/api/system/metrics` 查看活跃传输数 `reelvault_stream_active`、发现断连或淘汰旧请求后的清理时间 `reelvault_stream_cleanup_seconds` 和非流式 API 请求耗时 `reelvault_api_seconds`。Rust 的 `reelvault_rust_first_chunk_seconds` 记录首次正文写入完成时间，`reelvault_rust_io_seconds` 记录文件读取或 sendfile 调用时间（含套接字等待），`reelvault_rust_transfer_seconds` 记录到最后一次成功写入的耗时。清理计时从服务发现断连开始，客户端实际等待时间可用以下测试测量。

完成 `make native`、安装前端依赖及 Playwright Chromium 后，从 backend 目录执行以下命令。使用本机可播放的 MP4 文件，测试只读原文件并创建独立临时库。

```bash
.venv/bin/python -m benchmarks.playback --browser /path/to/10GB.mp4 /path/to/50GB.mp4
```

每个文件运行 100 次随机 Range 取消和 100 次 Chromium 跳转，全程并发访问已登录的文件夹 API。结果中的 `range_first_body` 为收到首块正文的时间，`abort_to_idle` 为客户端取消到活跃传输归零的时间，`chromium_seeked` 记录设置播放时间到浏览器触发 seeked 事件的时间。[本机测试记录](validation/local-playback-macos.json) 使用 H.264 测试画面和稀疏存储的静音 PCM 音轨。实际磁盘读取量受稀疏文件和系统缓存影响，机械盘、外接盘和分片封装需要单独复测。

## 可选 Rust 帧索引解析器

在 Linux 或 macOS 上安装 Rust、uv 和后端开发依赖（`cd backend && uv sync --frozen`），再从仓库根目录执行 `make native-test`。该命令用 maturin 构建 PyO3 扩展，安装到后端虚拟环境，运行时间戳一致性测试并比较两个独立进程的解析耗时和峰值内存。已有环境只需 `make native` 并重启服务。扩展使用 CPython 3.11+ 的稳定 ABI，每个系统和架构需要对应的 wheel。

从 `backend` 执行 `.venv/bin/reelvault` 即可使用已安装的扩展。重新执行精确同步（`uv sync`）可能移除单独安装的扩展，之后重新执行 `make native`。没有扩展或输入时间戳精度超出微秒时自动使用 Python。Docker 镜像包含 Rust 扩展，未安装扩展的发布包使用 Python，FFprobe 扫描、数据库和 API 不变。

## 路线图

后续计划（编辑能力、交互、评分/合集/全文搜索等）见 [TODO.md](TODO.md)。


## License

MIT

更多历史功能细则与运维说明已归档至 [docs/history/README-features-archive.md](docs/history/README-features-archive.md)。
