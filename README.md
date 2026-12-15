# xhpc

*xhpc is all you need.*

更方便地管理你在 XJTLU HPC 集群上的作业和文件。

## 安装

### macOS

支持 Apple Silicon 和 macOS 13 及以上版本。Homebrew 会同时安装 `XJTLU HPC.app` 和 `xhpc` 命令。

```sh
brew install --cask shisheng233/tap/xhpc
```

也可从 [Releases](https://github.com/ShiSheng233/xhpc/releases/latest) 下载应用。

macOS 应用和下方的 Linux 后台包都自带 SFTP 和 rsync，无需另装 rsync。文件传输默认使用 SFTP，`push`、`pull`、`sync` 可加 `--rsync` 通过 OpenSSH 做增量传输。学校 DTN 已提供远端 rsync。

### Linux 纯后台服务

纯后台版保留 CLI、MCP、SSH 和文件传输，只通过本机 Unix socket 提供服务，无需桌面环境、Node.js 或 pnpm。默认登录和 rsync 传输使用 OpenSSH 客户端。用 Rust 工具链、C 编译器、make 和 curl 在源码根目录构建。已有对应架构的压缩包时，直接执行解压命令即可。

```sh
make linux
mkdir -p ~/.local
tar -xzf target/release/xhpc-0.1.0-linux-$(uname -m).tar.gz -C ~/.local
```

将 `~/.local/bin` 加入 `PATH`。默认由首次需要服务的命令启动 daemon。也可用 systemd 管理常驻服务。切换前先用 `xhpc daemon stop` 停止同一配置的已有实例。

```sh
install -Dm644 ~/.local/share/xhpc/xhpc.service ~/.config/systemd/user/xhpc.service
systemctl --user daemon-reload
systemctl --user enable --now xhpc.service
xhpc status
```

用 `systemctl --user restart xhpc` 加载配置变更，用 `journalctl --user -u xhpc` 查看日志。用户服务停止后，调用需要后台服务的命令仍会自动启动独立实例。若需退出登录后继续运行，可由管理员为该用户启用 linger。

## 连接集群

在用户配置文件中填写集群用户名。macOS 使用 `~/Library/Application Support/xhpc/config.toml`，Linux 使用 `${XDG_CONFIG_HOME:-$HOME/.config}/xhpc/config.toml`。默认使用 SSH Agent 或默认密钥。systemd 用户服务使用的 Agent 需在服务环境中提供 `SSH_AUTH_SOCK`。

```toml
[auth]
username = "your_username"
```

使用密码时，可在 `[auth]` 下设置 `env_file`，指向含 `HPC_USERNAME` 和 `HPC_PASSWORD` 的文件，路径需为绝对路径，建议权限为 `0600`。macOS 也可改用 `keyring = true`，并在钥匙串中保存服务名为 `xhpc`、账户为集群用户名的密码。两种密码来源只能选一种。

连接前请确认校园网或 aTrust 可用。校外访问建议配合 [zju-connect](https://github.com/Mythologyli/zju-connect) 使用。

首次连接前，请核验登录节点和传输节点的 SSH 主机密钥，并将其保存到 `~/.ssh/known_hosts`。

```sh
xhpc connect         # 登录集群
xhpc dashboard       # 打开本地看板（需构建 dashboard）
xhpc jobs            # 查看作业队列
xhpc jobs --history  # 查看历史作业
xhpc status          # 查看连接状态
```

默认连接 SIP。使用 XEC 时，将 `[login]` 的 `host` 设为 `"xeclogin.hpc.xjtlu.edu.cn"`，未指定 `[transfer].host` 时会自动使用 `xecdtn.hpc.xjtlu.edu.cn`。两个校区的 [GPFS 存储相互独立](https://hpc.xjtlu.edu.cn/system/)，请为不同校区使用各自的配置文件和主机密钥记录。

默认只允许查询。需要其他操作时，在 `[permissions]` 下按需开启 `transfer`（文件传输）、`submit`（提交作业）、`control`（控制作业）或 `shell`（执行任意远程命令）。改完配置后运行 `xhpc daemon stop`，下次调用会加载新配置。

## 文件传输

单个文件可直接上传或下载。更新已有目录或大文件时，建议用 `--rsync`。加 `--verify` 可发现大小和修改时间都没变的内容差异。目录同步保留目标端的其他文件。

```sh
xhpc push ./input.csv '~/Datasets/input.csv' --wait
xhpc pull '~/results/report.csv' ./report.csv --wait
xhpc sync ./src/ '~/FYP/main/src/' --rsync --verify --dry-run
xhpc sync ./src/ '~/FYP/main/src/' --rsync --verify
```

去掉 `--dry-run` 后开始传输。未指定 `--wait` 时返回任务 ID，可用 `xhpc transfers` 查看进度，`xhpc transfer cancel ID` 取消，`xhpc transfer resume ID` 续传。最多同时运行 4 个传输任务。

## 编辑远端文件

在用户配置的 `[permissions]` 下开启以下三项。`edit` 默认关闭，启用后看板和 CLI 可以直接替换远端文件。改完后重启 daemon。

```toml
[permissions]
query = true
transfer = true
edit = true
```

看板中打开「文件」，点击文件名，在预览页选择「编辑」。使用 `Ctrl+S` 或 `⌘S` 保存到原路径。编辑无需托盘。支持现有的 UTF-8 普通文本文件，最大 2 MiB。受保护的路径、符号链接和超出 FYP 上传范围的文件不可编辑。

纯后台版也可从终端编辑。按顺序使用 `VISUAL`、`EDITOR`，都未设置时在 Unix 上使用 `vi`，在 Windows 上使用记事本。图形编辑器需等待文件关闭，例如 `code --wait`。

```sh
xhpc edit '~/FYP/main/scripts/train.sh'
VISUAL='code --wait' xhpc edit '~/FYP/main/src/train.py'
```

CLI 在私有临时目录中打开副本。编辑器正常退出且内容有变化时，才会写回远端。若远端版本已变，保存会停止。网页保留当前草稿，CLI 会显示保留的本地副本路径。请比对远端最新版本后再合并修改。

## MCP

下例使用 Homebrew 安装路径。Linux 请改成用户目录下 `~/.local/bin/xhpc` 的完整绝对路径。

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

更多命令见 `xhpc --help`。代理设置、Windows 构建和开发说明见 [DESIGN.md](DESIGN.md)。
