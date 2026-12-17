# xhpc (XJTLU HPC) 客户端设计

完整构建仅通过 macOS Homebrew 提供。以下为源码构建说明。Linux 可部署纯后台服务，macOS 和原生 Windows 可启用 `XJTLU HPC` 托盘。

| 构建命令 | 功能 |
|---|---|
| `cargo build --release --locked --no-default-features` | 纯后台服务、CLI 和 MCP，无 HTTP 监听 |
| `cargo build --release --locked --no-default-features --features dashboard` | 另含本机网页看板，无托盘和系统文件选择器，可用 `xhpc dashboard --print-url` 获取本机访问地址 |
| `cargo build --release --locked` | 默认启用 `tray`，包含 `dashboard`。原生托盘仅在 macOS 和 Windows 构建，Linux 仅带看板 |

所有构建需要 Rust 工具链。包含看板时还需要 Node.js 24 或更新版本和 pnpm 12。Cargo 会按 `ui/pnpm-lock.yaml` 安装依赖，编译 `ui/` 并将产物嵌入可执行文件。首次构建需要下载依赖。仅构建网页可运行 `pnpm --dir ui install --frozen-lockfile` 和 `pnpm --dir ui run build`，产物位于 `ui/dist/`。运行 xhpc 无需 Node.js。

macOS 菜单栏使用 AppKit，仅支持 Apple Silicon 和 macOS 13 及以上。面板显示登录节点和 DTN 连接状态，底部可打开看板、设置通知或退出。构建时需要 Xcode 或包含 Swift 编译器的 Command Line Tools。Windows 使用系统托盘菜单。

`make app` 和 `make linux` 从官方源码构建独立的 rsync，首次构建用 curl 下载并核对 SHA-256。离线构建可预先将 `packaging/build-rsync.sh` 指定的源码压缩包放入 `target/rsync/`。macOS 将 rsync 放在应用的 `Contents/Helpers/`，Linux 将它和后台程序放在 `libexec/xhpc/`。两个包都附带 rsync 的 GPL 许可证、对应源码和构建脚本，分别位于 `Contents/Resources/rsync/` 和 `share/xhpc/rsync/`。单独使用 Cargo 构建的程序从 `PATH` 查找 rsync。

在 macOS 上执行 `make app`，生成 `target/release/XJTLU HPC.app`。双击启动，从菜单栏打开看板或退出。应用与 CLI 共用默认用户配置，也可用 `open "target/release/XJTLU HPC.app" --args --config /absolute/path/config.toml` 指定配置。若相同配置的 daemon 已运行，请先从原托盘退出。应用使用本地临时签名，未经过 Apple 公证。

`make dist` 在 `target/release/` 生成本地测试用的临时签名 ZIP 和 SHA-256 校验文件。

正式发布使用 `make release`。钥匙串中需有团队 `K43V8XURBW` 的 Developer ID Application 证书和私钥，以及 `notarytool` 的 `transcriber-notary` 凭据。可用 `TEAM_ID`、`SIGN_IDENTITY` 和 `NOTARY_PROFILE` 覆盖。公证凭据与 `[auth]` 的 SSH 密码配置无关。

1. `make release-sign` 使用 Hardened Runtime 和安全时间戳依次签署 rsync、CLI 和应用。
2. `make release-notarize` 将应用提交 Apple 公证。若等待中断，运行 `make release-staple` 继续原有提交。通过后装订公证票据，校验 Gatekeeper，在 `target/distribution/` 生成 `xhpc-<版本>.zip` 和 SHA-256 文件。
3. `make release-cask` 校验最终 ZIP，直接更新本地 `homebrew-tap` 的 `Casks/xhpc.rb`。可通过 `TAP_DIR` 指定 tap 仓库路径。

`make release` 不推送仓库。将最终 ZIP 上传到 `ShiSheng233/xhpc` 的 `v<版本>` Release 后再推送 tap。发布后可用 `brew install --cask shisheng233/tap/xhpc` 安装应用及 `xhpc` 命令。MCP 客户端可使用 `/opt/homebrew/bin/xhpc` 和参数 `["mcp"]`。

以上命令生成 `target/release/xhpc`（Windows 为 `xhpc.exe`）。直接运行会启动本机 daemon，包含原生托盘时一并启动。切换构建版本前先停止原 daemon。`xhpc --help` 列出命令，`xhpc mcp` 通过 stdio 启动 MCP 服务。MCP 客户端的命令填写可执行文件绝对路径，参数为 `["mcp"]`，指定可信配置时使用 `["--config", "配置文件绝对路径", "mcp"]`。

```bash
cargo run -- config
cargo run -- --dry-run shell gpudebug -p gpu4090 -w gpu4090n3 -t 00:15:00
cargo run -- --dry-run exec --profile gpudebug -- nvidia-smi
cargo run -- --dry-run sbatch --cwd '~/FYP/main/' scripts/train.slurm mosei all A baseline
cargo run -- --dry-run wait 101_0 101_1 --until any-finished
cargo run -- status
cargo run -- dashboard
cargo run -- daemon stop
```

### Linux 纯后台服务

在 Linux 上用 Rust 工具链、C 编译器、make 和 curl 从源码构建。纯后台版无需桌面环境、Node.js 或 pnpm。默认登录和 rsync 传输使用 OpenSSH 客户端。

```sh
make linux
mkdir -p ~/.local
tar -xzf target/release/xhpc-0.2.1-linux-$(uname -m).tar.gz -C ~/.local
```

将 `~/.local/bin` 加入 `PATH`。默认由首次需要服务的命令启动 daemon。MCP 使用 `~/.local/bin/xhpc` 的完整绝对路径。若要改由 systemd 管理，先用 `xhpc daemon stop` 停止同一配置的已有实例。使用 SSH Agent 时需在用户服务环境中提供 `SSH_AUTH_SOCK`。

```sh
install -Dm644 ~/.local/share/xhpc/xhpc.service ~/.config/systemd/user/xhpc.service
systemctl --user daemon-reload
systemctl --user enable --now xhpc.service
xhpc status
```

用 `systemctl --user restart xhpc` 加载配置变更，用 `journalctl --user -u xhpc` 查看日志。用户服务停止后，调用需要后台服务的命令仍会自动启动独立实例。若需退出登录后继续运行，可由管理员为该用户启用 linger。

### 当前 CLI 配置

从用户配置目录的 `xhpc/config.toml` 读取覆盖项（macOS 为 `~/Library/Application Support/xhpc/config.toml`，Linux 默认为 `~/.config/xhpc/config.toml`，Windows 为 `%APPDATA%\xhpc\config.toml`），也可用 `--config FILE` 指定可信文件。`xhpc config` 显示合并后的配置。默认只有 `[permissions]` 中的 `query` 开启。可分别启用 `transfer`、`edit`、`submit`、`control`、`tunnel` 和 `shell`。`shell` 允许执行任意远端命令。`scontrol` 只读入口为 `show`、`ping` 和 `version`。修改可信配置后用同一个 `--config` 路径执行 `daemon stop`，下次调用会使用新设置。

默认使用本机用户名和 SSH Agent 或默认密钥，可在 `[auth]` 指定 `username` 和 `identity_file`。密码可从系统凭据库中服务名为 `xhpc`、账户为 `username` 的条目读取，需设置 `keyring = true`。也可将 `env_file` 设为含 `HPC_USERNAME`、`HPC_PASSWORD` 的可信文件。两种密码来源互斥。认证文件及可选的 `known_hosts` 均使用绝对路径。请事先通过可信渠道分别核验并保存登录节点和 DTN 的主机密钥。OpenSSH 跳过用户 SSH 配置，密码认证需要支持 `SSH_ASKPASS_REQUIRE=force`。内置 SSH 使用 OpenSSH 格式的主机公钥记录，支持散列主机名，使用加密身份密钥时请先加载到 Agent。

macOS 默认复用系统 [OpenSSH](https://man.openbsd.org/ssh_config#ControlMaster) 的主连接。控制套接字位于当前用户私有的 `~/.xhpc/`（权限 `0700`），按 daemon、主机、端口、用户和认证配置区分。`[login]` 中的 `native = true` 可切换到内置 SSH。原生 Windows 使用内置 SSH 复用连接，无需 WSL。`xhpc status` 和 `daemon status` 不启动服务。`daemon run --headless` 在前台运行且不显示托盘。`daemon stop` 遇到活跃操作会拒绝退出，`--force` 可中断本地通道和传输。

### 通过代理连接

默认直连。使用 [zju-connect](https://github.com/Mythologyli/zju-connect) 时，先在本机完成 aTrust 登录，建议只在回环地址监听。在可信配置中添加以下内容即可让登录节点、DTN 的 SFTP 和 rsync 共用代理。

```toml
[proxy]
type = "socks5"
host = "127.0.0.1"
port = 1080
```

使用 HTTP CONNECT 时改成 `type = "http"` 和 `port = 1081`。端口按实际监听值填写。两种协议均使用免认证代理，由代理解析目标域名。SSH 仍校验目标服务器的主机密钥。代理连接失败时直接报错。移除整个 `[proxy]` 表可恢复直连。变更后用相同配置路径执行 `xhpc daemon stop`，再运行 `xhpc connect`。

### 命令和看板

命令预览将 `--dry-run` 放在子命令之前，无需认证。**传输预览会登录 DTN**，比较源与目标。`exec` 的单个字符串由远端 `bash -c` 解释，多个参数逐项传递。`--stdin` 转发标准输入，`--timeout` 以秒为单位，`--max-output` 分别限制 stdout、stderr 的字节数。`exec --json` 包含退出码、耗时和截断信息。本地超时无法证明远端作业已经终止。

`jobs --history` 默认查询近七天的记账记录和当前队列。`jobs --assign --group demo 101_0 101_1` 添加本地批次标签，`jobs --group demo --history` 按批次查历史。`jobs 101_0 --details` 查询详情，`logs 101_0 --stream stderr -f` 跟随错误日志。`jobs --json` 和 `wait --json` 返回结构化列表。`wait` 需指定 `--until any-finished` 或 `--until all-finished`，等待数组时传入明确的子任务 ID。文件和日志读取使用登录节点的 `python3 -I -S`，交互终端使用 Bash。

`dashboard` 打开本机看板。`dashboard --print-url` 输出含临时访问凭据的链接，请勿分享。页面打开后凭据只保存在当前页面内存中，重新载入时请从托盘或命令行重新打开。
顶栏可切换中文和英文、暂停自动刷新或立即刷新。侧栏可切换系统、浅色和深色主题。切换语言不改变当前查询或日志位置。
从侧栏返回时，会保留上次的筛选、分页和滚动位置。最近查看的列表和资源报告会先显示上次数据，再后台刷新。网络中断时可查看最后更新时间，开启自动刷新后会在恢复连接时重试。文件正文、作业详情和日志不会跨页面复用。
同一次登录中，账户、QoS、QoS 对应的分区和排队诊断使用的 GPU 配置最多缓存 10 分钟。包含存储用量的资源概况和 `all` 中的账户报告最多缓存 30 秒。单独查询存储配额、分区和节点的实时状态，以及提交前检查都会读取最新数据。看板资源页的「立即刷新」、`xhpc resources --refresh` 和 `xhpc_resources` 的 `refresh = true` 可跳过缓存。
打开看板的「作业队列」时，先从本机登记的批次或实验中选择一项，再查询该批次的作业和依赖图。清除选择后返回批次选择。批次内保留已结束的作业。调度器和记账系统均未返回记录时，状态显示为未知。
「历史记录」默认显示当前队列和近七天的记账记录，包括未分批的作业。选择批次后按该批次的作业号查询，不限于近七天。每页默认 10 条，可切换到 20 或 50 条。筛选覆盖所有已查询的记录，翻页不发起新的集群查询。两个页面都按作业号倒序排列，可搜索批次或实验。选择分区或输入关键词后，点击状态计数即可筛选，再点一次可取消。

作业离开 `scontrol` 后，优先使用 `sacct` 的 `StdOut` 和 `StdErr`。集群不支持这两个字段时，尝试从 `SubmitLine` 中识别 `sbatch` 的 `-o`、`--output`、`-e` 和 `--error`。路径不全且集群保留了提交脚本时，从 `sacct --batch-script` 返回的原始 `#SBATCH` 指令补充路径。命令行选项优先。看板不展示完整提交命令或脚本正文。已识别的 `srun` 和 `salloc` 作业没有批处理日志时，不推算 `sbatch` 文件名。
没有可用的标准输出路径时，按工作目录下的 `slurm-%j.out` 推算，数组任务使用 `slurm-%A_%a.out`。没有单独指定标准错误路径时，两个标签页读取同一文件。作业排队、配置或运行期间，首次读取的日志文件尚未生成时，网页会按刷新设置等待，`logs -f` 会继续跟随，`xhpc_logs` 返回 `waiting = true`。
顶栏显示校区、登录节点和 DTN。官方域名按角色校验，不能互换。自定义路由显示为自定义集群。依赖图使用 [Dagre](https://github.com/dagrejs/dagre) 在本机布局。按批次或实验查询时，图中显示整个批次，包括没有依赖的作业。表格翻页和状态筛选不改变批次图。按关键词筛选时，图中显示跨页的匹配结果。列表图会补充提交时记录的依赖。未筛选时的本页依赖图和单个作业的直接关联图最多显示 40 个节点和 64 条边。
拖动画布空白处可平移，触控板捏合可缩放。使用「适应窗口」查看全图，或全屏查看。悬停或聚焦作业会高亮上下游，点击「失败」可依次定位异常结束的作业并查看下游关联。刷新保留当前视角。

文件浏览器从远端主目录开始，每次列出 100 项。可输入 `~/目录` 或绝对路径。启用 `permissions.query` 和 `permissions.transfer` 且托盘运行时，可点「上传文件」选择本机文件，或点远端文件旁的「下载」选择保存位置。请在系统对话框中确认来源和目标，同名文件可能被替换。daemon 通过 SFTP 与 DTN 直接传输，网页不接收文件内容，也不能指定本地路径。关闭网页不影响已经开始的传输，可在「文件传输」查看进度。
点击路径中的目录名可逐级返回。文件名搜索、隐藏文件开关和按名称、大小、修改时间排序都作用于整个目录。目录始终排在文件前。按 `⌘⇧.` 或 `Ctrl+Shift+.` 切换隐藏文件。

文件浏览器上传和下载不限制文件大小。点击文件名可按 64 KiB 分页预览 UTF-8 文本。作业日志面板仍限单个日志不超过 32 MiB，更大的日志可在文件浏览器中分页预览或下载。

### 编辑远端文本

同时开启 `query`、`transfer` 和 `edit` 后，看板预览页和 `xhpc edit` 可编辑不超过 2 MiB 的 UTF-8 普通文件。打开时从 DTN 读取完整文件，保存时重新连接 DTN。编辑期间无需保持连接。编辑遵守预览和上传的路径限制，不接受符号链接、含 NUL 的文件、所有者不可写的文件或带特殊权限位的文件。

保存前会校验暂存内容并核对原路径、内容、所有者、组和权限。若 daemon 已重启，旧版本也需要重新打开。DTN 必须支持 `posix-rename@openssh.com`，且同目录新文件必须能保留原所有者和组。替换会保留普通权限位和执行位。替换生成新 inode，无法保证保留额外 ACL、扩展属性或硬链接关系。外部程序仍可能在最后一次核对与重命名之间改写文件，避免同时使用多个工具写入同一路径。

同一 daemon 内，尚未确定最终文件名的排队上传按目标目录保护，解析路径后按实际范围判断冲突。保存回执丢失时只回读核对。内容吻合时网页以本次提交的版本为基准，保存期间继续输入的内容仍是未保存的修改。核对失败时保留草稿。外部程序和其他 daemon 不共享路径保护。

## 1. 工具的职责

给人和 Agent 提供一个熟悉 Slurm 的 SSH 客户端。Agent 决定用哪个代码版本、同步哪些文件、申请什么资源、何时等待或重试。客户端执行指定操作，返回原始输出和必要的结构化信息。Slurm 负责排队、分配、依赖和资源释放。

- CLI 和 MCP 共用执行逻辑。CLI 支持交互终端和长等待，MCP 提供结构化调用和增量读取。
- 本地 daemon 复用登录连接，持有打开的终端和已发起的传输，为托盘与网页提供状态。
- 集群端沿用 SSH、Slurm、SFTP 和可用的 rsync。无需安装远端服务，不依赖 HPC Studio 的内部接口，不修改现有 `.slurm` 脚本。
- 不做实验编排、自动选卡、失败重提、终端复用器或批作业终端接管。仅在用户明确订阅后检查通知条件。

## 2. 连接与进程生命周期

**托盘跟随本地 daemon。登录 SSH 跟随实际使用。DTN 连接跟随单次传输。** 三者分别管理。

| 对象 | 何时启动 | 何时结束 |
|---|---|---|
| 本地 daemon 和原生托盘 | 首次需要后台服务的 CLI / MCP 调用，或用户打开应用 | 用户从托盘退出或执行 `xhpc daemon stop`。空闲、断网和关闭网页都不触发退出 |
| 登录 SSH | 首次登录节点操作或 `xhpc connect` | 空闲达到配置时长、显式断开或连接失效。下一次需要时重新连接 |
| DTN 连接 | 上传、下载或同步任务实际开始，包括需要访问目标端的预览 | 本次任务完成、失败或取消后立即关闭。无待机连接，下次传输重新建立 |
| 作业隧道 | `xhpc tunnel JOB_ID --port PORT` 启动独立的内置 SSH 连接，需 `query` 和 `tunnel` 权限 | `tunnel close ID`、退出 daemon、转发失败或无法确认原分配时关闭。每 15 秒复查本人运行中作业的节点列表与开始时间 |
| Slurm 批作业 | `sbatch` 被调度器接受 | 由 Slurm 管理。关闭 CLI、SSH、网页或 daemon 均不取消已提交的批作业 |

### 登录 SSH 的空闲判定

同一可信连接配置、主机和用户复用 SSH 连接，每个命令或 PTY 使用独立通道。最后一个占用连接的操作结束时开始计时。新操作到达时取消计时，超时关闭前再次确认没有使用者。

- 正在执行的命令、尚在排队的交互申请、打开的 PTY、持续读日志的通道都占用连接。即使终端长时间没有输出，也不能按空闲断开。
- 已提交的批作业、DTN 传输、托盘、空闲的 MCP 客户端和本地状态查询不占用登录连接。SSH keepalive 包不重置空闲计时。
- `xhpc wait` 和可见网页只在实际查询期间使用登录连接。等待间隔超过超时值时，下次查询按需重连。隐藏或关闭网页后停止自动刷新。
- 超时后托盘显示登录节点已断开。查看托盘、执行 `xhpc status` 或查看本地传输进度都不会为了刷新状态而登录。手动断开遇到活跃通道时，先列出受影响的操作，避免误关终端。
- 网络中断或电脑睡眠后，下一次操作检查连接。丢失的 PTY 标记为已断开，不将旧输入重放到新 Shell。提交或执行结果不明时不自动重试。

### 配置示例

用户级配置保存可信主机、认证来源、权限、超时和交互预设。以下 `15m` 是建议的初始空闲时长，`30m` 是示例作业时限，二者互不影响。

校内登录节点与 DTN 共享同一校区的 [GPFS 文件系统](https://hpc.xjtlu.edu.cn/system/)。默认使用 SIP。将 `login.host` 设为 `xeclogin.hpc.xjtlu.edu.cn` 时，省略 `transfer.host` 即可使用 XEC 的 `xecdtn.hpc.xjtlu.edu.cn`。两个校区的存储相互独立，混用不同校区的官方登录节点和 DTN 会报错。自定义主机名仍按显式配置连接，请自行确认存储一致。

```toml
[tray]
name = "XJTLU HPC"

[login]
host = "login.hpc.xjtlu.edu.cn"
port = 22
idle_timeout = "15m"

[transfer]
host = "dtn.hpc.xjtlu.edu.cn"
port = 22

[shell.cpudebug]
partition = "cpudebug"
qos = "cpudebug"
cpus = 4
time = "00:30:00"

[shell.gpudebug]
partition = "gpudebug"
qos = "gpudebug"
cpus = 4
gpus = 1
time = "00:30:00"
```

项目配置可以指定远端工作目录、同步路径及排除规则。FYP 默认工作目录为 `~/FYP/main/`，数据根目录为 `~/Datasets/MMSA-DATA/`。在远端解析 `~`，不把本机用户目录或固定的 GPFS 路径拼进去。项目不能自行更换凭据接收主机或提高权限。

项目顶层可设 `campus = "sip"` 或 `campus = "xec"`。只接受匹配的官方登录节点和 DTN。未绑定时允许自定义主机。约束对所有显式加载此项目的 CLI 和 MCP 调用生效。

通过 `--project FILE` 显式加载项目配置。`local` 相对项目文件解析，命令行路径相对调用目录解析。以下配置可放在本地项目根目录，使用 `xhpc --project project.toml sync --dry-run` 查看计划。

```toml
cwd = "~/FYP/main/"
local = "."
remote = "~/FYP/main/"
include = ["src/**", "scripts/**"]
exclude = ["**/outputs/**", "**/__pycache__/**"]
```

## 3. 执行与交互

| 用途 | 登录节点 | Slurm 计算节点 |
|---|---|---|
| 独立命令 | `xhpc exec 'pwd'` | `xhpc exec --profile gpudebug -- nvidia-smi` |
| 交互终端 | `xhpc shell` | `xhpc shell gpudebug` 或 `xhpc shell cpudebug` |
| 批处理 | 从登录节点提交 | `xhpc sbatch scripts/train.slurm mosei all A baseline` |

登录节点用于轻量查询、文件管理和提交。训练、GPU 检查和批量数据处理通过 Slurm 执行。`exec` 每次独立运行，支持工作目录、环境变量、stdin、超时和输出上限。返回 stdout、stderr、退出码、耗时和截断标记。连续操作需要保留 `cd`、`export` 或 Conda 环境时使用 `shell`。

### 指定分区、QoS 和机器

```bash
# 使用预设，单次覆盖分区和时限
xhpc shell gpudebug -p gpu4090 -t 00:15:00

# 只申请指定节点，仍由 Slurm 决定能否分配
xhpc shell -p gpu4090 -q gpudebug -w gpu4090n3 --gres=gpu:1 -c 4 -t 00:15:00

# CPU 交互调试
xhpc shell cpudebug --cpus 2 --mem 8G --time 15m
```

`-p` 选择 partition，`-q` 选择 QoS，`-w` 对应 `--nodelist`。预设只展开参数，显式参数优先。节点名、资源和时限仅为示例。用 `slurm-tool -q`、`sinfo` 和 `scontrol` 核对实时权限、节点归属和可用性。指定节点不可用时如实返回排队原因或错误，不擅自换分区或节点。

交互请求在登录节点的 SSH PTY 内运行 `srun`。例如 `xhpc shell gpudebug` 按上面的配置展开为：

```bash
srun -N 1 -n 1 -p gpudebug -q gpudebug --gres=gpu:1 -c 4 -t 00:30:00 --pty bash -il
```

`exec --profile` 同样使用 `srun`，直接运行目标命令，保留独立输出流。申请中的交互终端返回 `pending`，只有计算节点上的 Shell 确认就绪后才允许写入。失败时关闭该通道并返回 Slurm 错误，绝不让后续命令落到登录节点。正常 `exit` 结束本次 `srun`，由 Slurm 释放本次分配。意外断线后按作业号核对状态，不假定资源已释放。

## 4. Slurm 与 Agent 接口

CLI 保留 `sinfo`、`squeue`、`sacct`、`scontrol`、`sbatch`、`scancel` 的原生参数。结构化查询支持 `--json`。MCP 使用官方 Rust SDK，经 stdio 暴露以下工具，共用 CLI 的权限和数据定义。

| MCP 工具 | 行为 |
|---|---|
| `xhpc_status` | 返回本地已知的 daemon、登录连接、DTN 和传输状态 |
| `xhpc_exec` | 独立执行命令，可带 Slurm 资源参数 |
| `xhpc_shell_open`、`xhpc_shell_read`、`xhpc_shell_write`、`xhpc_shell_close` | 通过会话 ID 操作真实 PTY。可选预设或原生资源参数，按游标读新增输出，可发送 Ctrl-C |
| `xhpc_files` | 列目录、查看元数据、有界读取文件 |
| `xhpc_transfer`、`xhpc_transfers` | 发起传输，按 ID 查询、取消或续传 |
| `xhpc_resources` | 查询分区、节点、QoS、账户和存储配额 |
| `xhpc_preflight` | 检查远端脚本、工作目录、项目同步、存储配额、资源申请和同名排队作业 |
| `xhpc_results_pull` | 根据本地批次记录和项目 `[results]` 配置发起下载，返回每项的传输 ID 或错误 |
| `xhpc_sbatch` | 原生参数数组加远端脚本路径或 stdin 脚本，返回作业号和调度器警告 |
| `xhpc_jobs`、`xhpc_logs` | 当前队列、历史、依赖、排队原因、日志定位和增量读取 |
| `xhpc_usage` | 按 `id` 读取 `sacct` 主记录及步骤，返回 CPU 效率、单任务内存峰值、排队时长、GPU 卡时和可用的 GPU 记账峰值 |
| `xhpc_why` | 按 `id` 解释排队原因，附原始原因、预计开始时间、同 QoS 本人运行数、相关上游状态和分区信息 |
| `xhpc_tunnel` | `open` 需 `job_id` 和 `port`，可指定 `node`、`local_port`。`list` 查看活动隧道，`close` 按隧道 `id` 关闭 |
| `xhpc_scancel` | 显式取消指定作业，支持数组子任务 ID |

### 提交、等待和排错

- 普通 `sbatch` 使用远端现有文件，不隐式上传、切换版本或改写 `#SBATCH`。临时脚本允许从 stdin 提交。`--group` 在收到作业号后记录本地批次、提交时间、工作目录、可识别的脚本路径、资源选项和依赖，可用 `--revision` 和 `--output-dir` 补充版本与输出目录。不保存 stdin 脚本、环境变量或完整命令。已有作业可按 ID 补入分组。
- `preflight SCRIPT [--cwd DIR]` 读取远端脚本开头的 `#SBATCH` 指令，不执行脚本。检查时使用当前用户的权限、分区、QoS、GPU 配置容量和存储配额。GPU 容量不代表当前空闲数量。已配置同步目录时，按大小和修改时间预演 SFTP 上传，否则仅检查 DTN 的 SFTP 主目录。`ok` 为真表示工作目录和脚本可用且无明确失败，仍需逐项查看 `warn` 和 `unknown`。检查不保证调度器一定接受作业。
- 用 `sbatch --parsable` 提取作业号，ID 按字符串处理，保留 `3337983_0` 这类数组标识。提交后连接中断且未收到确认时，返回 `submission_unknown`，交由 Agent 查询后决定下一步。
- `xhpc wait` 仅在 CLI 中提供，调用者显式指定条件，例如 `xhpc wait 3338762 3338763 --until any-finished`。合并同批查询、限制频率。中止等待或 `xhpc logs ID -f` 只停止观察，不取消作业。
- 当前状态查 `squeue`，详情查 `scontrol`，结束后查 `sacct`。队列消失而记账尚未可见时标明状态待确认。`COMPLETED` 和 `0:0` 只说明调度层完成，产物由 Agent 或项目脚本核对。
- 失败时返回状态、退出码、日志路径、错误附近的少量原文、可见的受影响下游作业和继续读取的游标。找不到日志或无法确定原因时明确说明。日志截断、替换时通知调用方重置游标。

## 5. 文件传输

```bash
xhpc push ./data/ '~/Datasets/example/'
xhpc pull '~/FYP/main/src/outputs/s2/dec14/summary/' ./results/ --wait
xhpc sync ./src/ '~/FYP/main/src/' --dry-run
xhpc transfers
xhpc transfer wait "$TRANSFER_ID"
```

上传、下载、目录同步默认立即返回传输 ID。daemon 继续已发起的传输，CLI 或 Agent 结束不影响它。`--wait` 等待该次任务完成。进度提供已传字节、速度、状态和可用的剩余时间估计。退出 daemon 前提示正在进行的传输，退出后记录为中断，后续可显式续传。

`push` 和 `sync` 上传，`pull` 下载。目录传输复制目录内容。使用 `--include`、`--exclude` 选择相对路径，可重复传入。默认使用内置 SFTP，按文件大小和修改时间比较，`--verify` 增加 SHA-256 校验。`transfer cancel ID` 取消，`transfer resume ID` 显式续传。续传前检查源清单、目标和暂存内容。传输保留目标端的其他文件。DTN 不可用时报告错误，不自动改走登录节点。

`sync` 和 `preflight` 的同步预演按本地 `.gitignore` 筛选，SFTP 与 rsync 共用同一清单。仓库内从最近的仓库根目录开始读取，仓库外从同步目录开始。子目录规则优先，已排除的目录不再遍历。忽略规则按路径应用，不查询 Git 索引或全局配置，已跟踪文件也受规则约束。`!` 仅撤销 Git 忽略规则，无法绕过项目过滤、凭据保护和 FYP 限制。`push` 和 `pull` 不读取 `.gitignore`。

每个 daemon 最多同时执行 4 个传输任务，其他任务排队，排队时可以直接取消。每个任务独立连接 DTN。目录扫描按路径顺序生成清单，最多同时检查 16 个目标文件，SFTP 的 SHA-256 比对最多同时处理 2 个文件。SFTP 上传允许最多 64 个写请求在途，写入暂存文件并确认完成后再替换目标。续传先比对暂存文件与源文件的前缀。

普通上传和续传等待 SFTP 写入与关闭确认，检查暂存文件后再改名，不逐文件请求 `fsync`。rsync 沿用默认写入策略。编辑保存时，若 DTN 支持 `fsync@openssh.com`，对同目录暂存文件请求一次 `fsync`，失败则保留原件。`--verify` 检查内容，不能保证断电后数据仍在。学校不提供历史版本恢复，请单独备份重要文件。

`--rsync` 需要本地 OpenSSH 和两端兼容的 rsync，支持学校 DTN 的 3.1.3。先通过 SFTP 检查路径和文件清单，正式传输时补齐目标目录，再通过独立的 SSH 连接执行差量同步。`--verify` 由两端 rsync 分别计算校验值，避免先下载远端文件。校验结束后按 rsync 实际报告的变更更新文件数和逻辑字节数，仅更新时间的文件计为变更，数据量为零。`--dry-run` 不创建目录，单文件的目标父目录缺失时直接返回预检清单。

FYP 上传范围限定为 `src/`、`scripts/` 和明确指定的 `.bark.conf`，排除输出、缓存和本地凭据。`.env` 不上传。下载结果可只选 CSV、JSON 等文件，避免带回整个权重目录。

`--project FILE` 中的 `[sync]` 过滤上传，`[results]` 指定独立的下载目录和过滤规则。旧项目的顶层 `include` 和 `exclude` 仍可用，不能与 `[sync]` 混用。显式 `--include` 替代相应默认值，`--exclude` 追加排除项。普通 `pull` 省略路径时使用 `[results]` 的根目录，未配置时沿用顶层路径。

`results pull --group NAME` 要求项目中有 `[results]`。仅下载批次中已记录的输出路径，保留相对目录，每个输出目录单独应用过滤规则。根目录和输出路径请一致使用 `~/` 或绝对路径。没有记录、超出指定根目录、目标重叠或仅大小写不同会报错。支持 `--wait`、`--dry-run`、`--verify` 和 `--rsync`。批次读取需要查询权限，下载与预演需要传输权限。

## 6. 托盘、网页与安全边界

- macOS 原生菜单栏和 Windows 系统托盘随 daemon 出现，可查看 Login / DTN 连接状态、打开 Dashboard 和退出。macOS 应用可通过铃铛订阅系统通知。每分钟检查订阅的作业或批次，每 15 分钟检查已订阅的配额，每 10 秒检查已订阅的本地传输。首次读取的历史作业和已完成传输不触发通知。关闭应用后订阅失效。
- Dashboard 仅监听本机回环地址，校验本地访问凭据和请求来源。展示作业、历史、排队原因、批次和依赖、日志、资源、目录、传输和连接状态。普通上传和下载需本机确认。单独授权编辑后，网页可读取全文并提交修改，无权选择本机路径。网页不提供命令执行、作业提交、取消或终端输入。日志按不可信文本转义。
- 本地 IPC 仅限当前系统用户。按可信配置分别授予查询、传输、提交、作业控制和任意 Shell 权限。只读配置不能通过 `exec`、PTY 或原生命令透传绕过限制。
- 优先支持 SSH Agent、密钥和系统凭据库，兼容从受信任的本地 `.env` 读取 `HPC_USERNAME` 和 `HPC_PASSWORD`。分别校验登录节点和 DTN 主机密钥。认证失败不反复尝试，密码不进入参数、MCP 请求、日志和持久化记录。

## 7. 实现选型

使用 Cargo workspace，共享依赖版本、编译规则和 Cargo.lock。根目录执行 `cargo run -- --help` 启动 CLI，执行 `cargo check --workspace` 检查全部成员。

| Crate | 职责 |
|---|---|
| `xhpc` | CLI、MCP、daemon、IPC、托盘与本机网页 |
| `xhpc-config` | 应用标识、托盘名称、连接配置与默认预设装配 |
| `xhpc-slurm` | Slurm 资源类型与 CPU / GPU 调试预设 |
| `xhpc-client` | 登录连接、权限、命令、终端、作业查询与传输 |

| 模块 | 选型 |
|---|---|
| 接口与运行时 | `clap`、官方 `rmcp`、`tokio`、`serde`、`schemars` |
| SSH 与传输 | `russh`、`russh-sftp`，允许调用系统 OpenSSH、rsync |
| 本地通信 | `interprocess`，macOS 用 Unix domain socket，Windows 用 named pipe |
| 配置和凭据 | `toml`、`keyring`、`dotenvy`。用户目录保存批次记录与传输恢复信息 |
| 桌面 | `tray-icon`、`muda`，终端用 `crossterm` |
| 本地网页 | `axum` 提供只读查询和本机文件传输请求，React、shadcn/ui 和 Tailwind CSS 通过 Vite 打包，运行时不访问 CDN |

## 8. 关键验收场景

1. 只发起上传时只连接 DTN。传输完成、失败或取消后释放对应连接，查看历史进度不重连。并发传输结束一项不影响其余任务。
2. 提交一个长批作业后关闭所有客户端。达到空闲时限后登录 SSH 断开，托盘继续显示，作业仍由 Slurm 管理。下次 `xhpc jobs` 重新连接并查到状态。
3. 登录 SSH 空闲超时期间，正在排队的交互申请、无输出的 PTY 和长命令均不被误关。只剩 DTN 传输时允许登录 SSH 单独超时。
4. CPU / GPU debug 支持预设、参数覆盖和节点约束。申请失败后不能把排队期间的输入执行在登录节点。正常退出后核对分配结束。
5. 已有 `.slurm` 与 stdin 脚本均可提交。丢失提交回执时不重复提交。取消等待不取消作业，数组子任务和依赖能按原 ID 查询。
6. macOS 和无 WSL 的 Windows 都能从托盘打开本机网页，断开全部 SSH 不退出托盘，显式退出后托盘和本地服务一同结束。

## 参考

- XJTLU [节点与存储](https://hpc.xjtlu.edu.cn/system/)、[登录和传输](https://hpc.xjtlu.edu.cn/login/)、[交互调试](https://hpc.xjtlu.edu.cn/QA/)、[slurm-tool](https://hpc.xjtlu.edu.cn/job/slurm-tool/)
- Slurm [srun](https://slurm.schedmd.com/srun.html)、[sbatch](https://slurm.schedmd.com/sbatch.html)、[squeue](https://slurm.schedmd.com/squeue.html)、[sacct](https://slurm.schedmd.com/sacct.html)
- [MCP Rust SDK](https://github.com/modelcontextprotocol/rust-sdk)、[shadcn/ui](https://ui.shadcn.com/docs)
