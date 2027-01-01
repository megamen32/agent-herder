# BezHarness

[English](README.md) · [Русский](README.ru.md)

BezHarness（原名 **Agent Herder**）面向使用 AI 编程智能体的开发者：把目标拆成任务，把每项任务交给够用又不多花钱的模型，并在同一个网页控制台里查看哪些任务需要你介入。

<img src="docs/assets/readme-hero.png" width="800" alt="BezHarness 网页控制台，展示虚构的项目和编程会话">

## 安装

在装有 `curl` 和 Python 3 的个人 Ubuntu x86_64 电脑上运行：

```sh
curl -fsSL https://github.com/megamen32/agent-herder/releases/download/dev/install.sh | sh -s -- --channel dev --start-local
```

打开命令打印的本地地址。控制台无需连接智能体即可打开；接入任意一种受支持的智能体运行环境（harness）就能开始工作。

请仅在个人电脑上使用本地模式，不要将端口暴露到外部网络。

配置通知后，可以在手机或电脑上接收提问和任务完成提醒。

## 进阶

**开始使用**
- [接入第一个智能体运行环境](docs/local-install.md#connect-a-harness)
- [BezHarness 简明指南（英文）](docs/guide.md) · [工具总览（俄文）](docs/overview.md)
- [共享目标和任务清单](docs/goal-tree.md) · [模型路由](docs/system/models-and-routing.md)
- [自动驾驶](docs/autopilot.md) · [提问](docs/system/human-requests.md) · [完成提醒](docs/owner-notices.md)

**配置与维护**
- [仅安装、更新与故障排查](docs/local-install.md)
- [从源码构建或使用自定义配置](docs/local-install.md#build-from-source)
- [接入 MCP 与配置 HTTP 访问](docs/local-install.md#mcp-and-http-access)
- [发布渠道](docs/release-channels.md) · [多机运行](docs/harness-mesh.md)
