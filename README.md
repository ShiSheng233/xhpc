# xhpc

xhpc 是西交利物浦大学（XJTLU）HPC 集群的 SSH 和 Slurm 客户端。用菜单栏看板查看作业依赖、日志和文件，用命令行或 MCP 提交作业、同步代码和下载结果。

## 安装

**目前仅通过 macOS Homebrew 提供完整构建**，支持搭载 Apple Silicon 的 Mac，系统要求为 macOS 13 或更高版本。

```sh
brew install --cask shisheng233/tap/xhpc
```

Homebrew 会安装菜单栏应用 `XJTLU HPC.app` 和 `xhpc` 命令。完整构建包含本地看板、后台服务、CLI、MCP、SFTP 和 rsync，无需单独安装传输工具。其他平台需自行从源码构建，见 [开发文档](DESIGN.md)。

## 首次连接

连接校园网或 aTrust，在 `~/Library/Application Support/xhpc/config.toml` 中填写集群用户名。默认使用 SSH Agent 或默认密钥。

```toml
[auth]
username = "your_username"
```

使用密码时，在 `[auth]` 下设置 `keyring = true`，并在 macOS 钥匙串中保存服务名为 `xhpc`、账户为集群用户名的密码。也可以用 `env_file` 指定含 `HPC_USERNAME` 和 `HPC_PASSWORD` 的文件，使用绝对路径并将权限设为 `0600`。两种密码来源只能选一种。

默认连接 SIP。使用 XEC 时，将 `[login]` 的 `host` 设为 `"xeclogin.hpc.xjtlu.edu.cn"`，xhpc 会自动选择对应的数据传输节点（DTN）。两个校区的 [GPFS 存储相互独立](https://hpc.xjtlu.edu.cn/system/)。

首次连接前，请核验登录节点和 DTN 的 SSH 主机密钥并保存到 `~/.ssh/known_hosts`。校外访问可配合 [zju-connect](https://github.com/Mythologyli/zju-connect) 使用。

```sh
xhpc connect         # 登录集群
xhpc dashboard       # 打开本地看板
xhpc jobs            # 查看作业队列
xhpc jobs --history  # 查看历史作业
xhpc status          # 查看连接状态
```

默认只允许查询。按需在 `[permissions]` 下开启 `transfer`（文件传输）、`edit`（编辑）、`submit`（提交作业）、`control`（控制作业）、`tunnel`（端口转发）或 `shell`（执行任意远程命令）。修改配置后运行 `xhpc daemon stop`，下次调用会自动加载新配置。

## 作业报告和通知

```sh
xhpc why 12345           # 排队原因、预计开始时间和排查建议
xhpc usage 12345_2       # 单个数组任务的资源利用报告
xhpc usage 12345_2 --json
```

看板的作业详情页也可点击「查看报告」。排队时展示 Slurm 原因、同一 QoS 下本人运行的作业数、相关依赖和分区信息。预计时间可能变化，分区的 GPU 配置不代表当前空闲数量。

看板的「计算资源」可打开学校的 Grafana 公共资源监控。使用 SIP 或 XEC 时，在作业详情中点击「作业监控」并选择节点，或点击「脚本与调度信息」查看学校保存的记录。数组作业请先选择具体任务。链接在新标签页打开，xhpc 不拉取或保存这些页面的数据。

资源报告列出排队时长、CPU 效率、单任务内存峰值、时限使用率和分配的 GPU 卡时。CPU 效率在作业结束后计算。只有 Slurm 记录了 GPU 指标时才展示原始峰值。缺失数据用 `—` 表示。

在 macOS 应用菜单栏点击铃铛，填写作业号（逗号或空格分隔，数组请写子任务号）或批次名。可另选传输完成、存储空间或文件数达到配额 90% 的提醒。点击 **Save** 并允许系统通知。订阅默认关闭，仅在本次应用运行期间有效。用 **Turn Off All** 停止订阅。

## 访问计算节点上的服务

在可信用户配置的 `[permissions]` 中开启 `query = true` 和 `tunnel = true`。先在自己的 Slurm 作业中启动有身份验证的服务，例如 Jupyter。登录节点必须允许 SSH 转发并能访问计算节点上的服务端口。仅绑定计算节点 `localhost` 的服务无法通过此方式访问。

```sh
xhpc tunnel 12345 --port 8888 --local-port 0
xhpc tunnel list
xhpc tunnel close TUNNEL_ID
```

用返回的 `local_address` 访问服务，保留服务自身的令牌或密码。省略 `--local-port` 时使用同号端口，`0` 表示自动选择。多节点作业须用 `--node` 选择已分配节点。隧道由后台服务管理，只监听 `127.0.0.1`。关闭隧道不会取消作业。

## 文件传输

默认通过 DTN 使用 SFTP。更新已有目录或大文件时，可加 `--rsync` 做增量传输。`--verify` 可发现大小和修改时间都没变的内容差异。目录同步保留目标端的其他文件。

```sh
xhpc push ./input.csv '~/Datasets/input.csv' --wait
xhpc pull '~/results/report.csv' ./report.csv --wait
xhpc sync ./src/ '~/FYP/main/src/' --rsync --verify --dry-run
xhpc sync ./src/ '~/FYP/main/src/' --rsync --verify
```

`--dry-run` 会连接 DTN 预览变更。去掉它即可开始传输。未指定 `--wait` 时命令会返回任务 ID，最多同时运行 4 个任务。

```sh
xhpc transfers           # 查看进度
xhpc transfer cancel ID  # 取消
xhpc transfer resume ID  # 续传
```

`sync` 默认遵守本地 `.gitignore`，跳过 `.git`，支持子目录规则和 `!` 反选。同步仓库中的 `src/` 时也会读取仓库根目录的规则。`--include` 不会强制上传被忽略的文件。需要单独上传时可用 `push`。`pull` 不受影响。

## 检查脚本和回收实验结果

用 `--project` 显式指定项目文件。可选的 `campus` 填 `sip` 或 `xec`。如果登录节点和 DTN 无法确认为指定校区，命令会在连接前停止。请用 `--config` 选择匹配的用户配置。以下 `project.toml` 将上传代码和下载结果的规则分开。本地相对路径以项目文件所在目录为准。

```toml
campus = "sip"
cwd = "~/FYP/main"
local = "."
remote = "~/FYP/main"

[sync]
include = ["src/**", "scripts/**"]
exclude = ["__pycache__", "outputs"]

[results]
remote = "~/FYP/main/src/outputs"
local = "results"
include = ["*.csv", "*.json"]
```

```sh
xhpc --project project.toml sync --dry-run
xhpc --project project.toml sync --wait
xhpc --project project.toml preflight scripts/train.slurm
xhpc --project project.toml sbatch --group baseline --revision "$(git rev-parse HEAD)" \
  --output-dir '~/FYP/main/src/outputs/run1' scripts/train.slurm
xhpc jobs --group baseline --history --json
xhpc --project project.toml results pull --group baseline --dry-run
xhpc --project project.toml results pull --group baseline --wait
```

`preflight` 只检查，不提交。请查看报告中的校区、`warn` 和 `unknown`。`--revision` 和 `--output-dir` 只记在本地，不切换代码版本，也不修改脚本的输出位置。上例假设脚本将结果写入 `run1`，下载时保留该子目录。看板的作业队列、历史记录和详情可查看批次和依赖关系。

## 编辑远端文件

在用户配置的 `[permissions]` 下开启以下三项。`edit` 默认关闭，启用后看板和 CLI 可以直接替换远端文件。改完后重启 daemon。

```toml
[permissions]
query = true
transfer = true
edit = true
```

在看板的「文件浏览器」中点击文件名，选择「编辑」，按 `⌘S` 保存到原路径。支持最大 2 MiB 的现有 UTF-8 文本文件。受保护的路径、符号链接和超出 FYP 上传范围的文件不可编辑。预览页会说明编辑按钮不可用的原因。分页预览和通过托盘上传、下载不限制文件总大小。

也可以从终端编辑。xhpc 依次查找 `VISUAL`、`EDITOR`，都未设置时使用 `vi`。图形编辑器需等待文件关闭，例如 `code --wait`。

```sh
xhpc edit '~/FYP/main/scripts/train.sh'
VISUAL='code --wait' xhpc edit '~/FYP/main/src/train.py'
```

CLI 在私有临时目录中打开副本。编辑器正常退出且内容有变化时，才会写回远端。若远端版本已变，保存会停止。网页保留当前草稿，CLI 会显示保留的本地副本路径。请比对远端最新版本后再合并修改。

上传或同步排队期间，编辑与上传目标重叠的文件会被拦截。若保存回执丢失，网页和 CLI 会重新读取远端内容核对，不会自动再次写入。核对失败时请保留草稿，网页可点击「核对远端文件」。

## MCP

在 MCP 客户端中添加以下配置。若 Homebrew 安装在自定义目录，用 `command -v xhpc` 查到的路径替换 `command`。

```json
{
  "mcpServers": {
    "xhpc": {
      "command": "/opt/homebrew/bin/xhpc",
      "args": ["mcp"]
    }
  }
}
```

更多命令见 `xhpc --help`。代理设置和源码构建步骤见 [开发文档](DESIGN.md)。
