# BezHarness

[English](README.md) · [Русский](README.ru.md)

原名 **Agent Herder**。仓库名和命令行工具名仍为 `agent-herder`。

在一个网页控制台或 MCP 客户端中查看编程代理的进度，找出等待回复的会话。源码构建需要 Git、Rust（通过 rustup 安装）、Node.js 22.12+ 和 npm。

```mermaid
flowchart LR
  A["编程会话"] --> B["BezHarness"] --> C["网页控制台或 MCP"]
```

## 安装

```sh
git clone https://github.com/megamen32/agent-herder.git
cd agent-herder
npm ci
npm run build
```

## 首次使用

按照[隔离配置指南](docs/dev-instance.md)创建独立的所有者配置、状态目录和租约目录。将示例路径替换为受保护的配置路径。

```sh
npm start -- --trusted-owner-profile /protected/owner.json --listen 127.0.0.1:18787 --web-root dist/web-static
```

打开 `http://127.0.0.1:18787/` 查看会话。新配置的列表可能为空。将 MCP 客户端连接到同一地址下的 `/mcp`，请求 `tools/list`。[HTTP 身份验证](docs/rust-http-auth.md) · [自动驾驶](docs/autopilot.md)
