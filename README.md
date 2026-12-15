# xhpc

*xhpc is all you need.*

更方便地管理你在 XJTLU HPC 集群上的作业和文件。

## 安装

支持 Apple Silicon 和 macOS 13 及以上版本。Homebrew 会同时安装 `XJTLU HPC.app` 和 `xhpc` 命令。

```sh
brew install --cask shisheng233/tap/xhpc
```

也可从 [Releases](https://github.com/ShiSheng233/xhpc/releases/latest) 下载应用。

## 连接集群

在 `~/Library/Application Support/xhpc/config.toml` 填写集群用户名。默认使用 SSH Agent 或默认密钥。

```toml
[auth]
username = "your_username"
```

使用密码时，可在 `[auth]` 下设置 `keyring = true`，并在钥匙串中保存服务名为 `xhpc`、账户为集群用户名的密码。也可设置 `env_file` 指向含 `HPC_USERNAME` 和 `HPC_PASSWORD` 的文件，路径需为绝对路径。两种密码来源只能选一种。

连接前请确认校园网或 aTrust 可用。校外访问建议配合 [zju-connect](https://github.com/Mythologyli/zju-connect) 使用。

首次连接前，请核验登录节点和传输节点的 SSH 主机密钥，并将其保存到 `~/.ssh/known_hosts`。

```sh
xhpc connect         # 登录集群
xhpc dashboard       # 打开本地看板
xhpc jobs            # 查看作业队列
xhpc jobs --history  # 查看历史作业
xhpc status          # 查看连接状态
```

默认连接 SIP。使用 XEC 时，将 `[login]` 的 `host` 设为 `"xeclogin.hpc.xjtlu.edu.cn"`，未指定 `[transfer].host` 时会自动使用 `xecdtn.hpc.xjtlu.edu.cn`。两个校区的 [GPFS 存储相互独立](https://hpc.xjtlu.edu.cn/system/)，请为不同校区使用各自的配置文件和主机密钥记录。

默认只允许查询。需要其他操作时，在 `[permissions]` 下按需开启 `transfer`（文件传输）、`submit`（提交作业）、`control`（控制作业）或 `shell`（执行任意远程命令）。改完配置后运行 `xhpc daemon stop`，下次调用会加载新配置。

## MCP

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
