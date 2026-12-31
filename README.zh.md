# BezHarness

[English](README.md) · [Русский](README.ru.md)

原名 **Agent Herder**。仓库名和命令行工具名仍为 `agent-herder`。

在一个网页控制台或 MCP 客户端中查看编程代理的进度，找出等待回复的会话。源码构建需要 Git、Rust（通过 rustup 安装）、Node.js 22.12+ 和 npm。

```mermaid
flowchart LR
  A["编程会话"] --> B["BezHarness"] --> C["网页控制台或 MCP"]
```

## 安装

Linux x86_64（glibc 2.35+）无需 Docker 或本地编译。下载通过完整 CI 的开发版：

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev
```

安装 Python 3 后，可以一条命令安装并启动个人本地控制台：

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev --start-local
```

启动器创建受保护的所有者配置，等待 `/health` 成功后显示本地地址。未安装 Codex 时，控制台无需连接任何代理即可启动。要稍后连接 Codex，请停止控制台，将 `codex` 加入 `PATH` 或通过 `AGENT_HERDER_CODEX_EXECUTABLE` 指定其路径，然后重新运行命令。如需登录，请执行打印的命令。保持终端打开，Ctrl-C 只停止该控制台。本地进程可以代表所有者操作，不要向外网开放端口或在共享主机上使用该模式。重新运行可更新版本并保留配置和数据，不会重启正在运行的控制台。[发布渠道](docs/release-channels.md)。

### 从源码构建

```sh
git clone https://github.com/megamen32/agent-herder.git
cd agent-herder
npm ci
npm run build
```

## 从源码或自定义所有者配置启动

按照[隔离配置指南](docs/dev-instance.md)创建独立的所有者配置、状态目录和租约目录。将示例路径替换为受保护的配置路径。

```sh
npm start -- --trusted-owner-profile /protected/owner.json --listen 127.0.0.1:18787 --web-root dist/web-static
```

打开 `http://127.0.0.1:18787/` 查看会话。新配置的列表可能为空。将 MCP 客户端连接到同一地址下的 `/mcp`，请求 `tools/list`。[HTTP 身份验证](docs/rust-http-auth.md) · [自动驾驶](docs/autopilot.md)
