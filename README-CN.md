<div align="center">

# cursor-byok

在 Cursor 中使用你自己的模型 API。

[下载](https://github.com/xujingfire/cursor-byok/releases) · [提交问题](https://github.com/leehainuo/cursor-byok/issues) · [English](./README.md)

[![Release](https://img.shields.io/github/v/release/xujingfire/cursor-byok?style=flat-square)](https://github.com/xujingfire/cursor-byok/releases)
[![License](https://img.shields.io/badge/license-MIT-blue?style=flat-square)](./LICENSE)
![Platforms](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey?style=flat-square)

</div>

![将 cursor-byok 连接到多种模型 API](./images/en-brand-1.png)

![cursor-byok 控制面板](./images/en-home-1.png)

## 项目简介

cursor-byok 是一个开源的本地 Cursor 模型网关。连接你自己的 OpenAI、Anthropic 兼容 API，继续使用工具调用、Skills、MCP 和多轮对话等 Agent 能力。

## 主要功能

- **自定义模型**：配置 API 地址、密钥、模型 ID 和请求参数。
- **模型管理**：添加、编辑、排序模型配置，并批量测试连接。
- **连接性能测试**：测量响应延迟和生成速度。
- **会话指标**：查看 Token 用量、缓存命中和对话活动。
- **跨平台运行**：支持 macOS、Windows 和 Linux。

![cursor-byok 模型设置](./images/en-model-1.png)

## 工作原理

```text
Cursor 客户端
    │
    │ Agent 请求与工具结果
    ▼
cursor-byok 本地服务
    │
    │ OpenAI / Anthropic 兼容请求
    ▼
你配置的模型 API
```

cursor-byok 在本机处理协议适配、模型请求转发、工具调用协调和会话状态。API Key 与应用设置保存在本地；模型请求仍会发送到你配置的服务商。

### Grok Build 更新后提示 `Unknown model ID`

如果模型列表里仍有自定义模型，BYOK 连接测试也通过，但聊天报错，Agent 可能切回了 HTTP/2。开启接管后，只要编辑器仍使用当前 BYOK 代理，服务就会每 5 秒检查一次 HTTP/1.1 SSE 设置。关闭面板、保留托盘进程也能自动修复。

在 macOS 和 Linux 上，BYOK 还会核对本机 Grok Build Agent Host 的启动模式。连续两次发现同一进程的协议不匹配时，BYOK 会请求支持空闲检查的后台进程重载。若有未结束的任务或待确认操作，30 秒后再试。重载后会复查新进程，在确认恢复前最多请求两次重载。整个过程保留编辑器窗口。

若接管设置已被清空，请在 BYOK 面板重新开启接管。需要自行选择网络协议时，先关闭接管。

## 项目初衷

许多 Agent 产品将工具能力与固定的模型、订阅和计费方案绑定，用户只能使用平台提供的模型通道。

cursor-byok 希望将模型选择权交还给用户。开发者可以充分利用已有的 API 和额度，选择适合自己的模型与服务商，并在需要时自行部署相关服务。

## 致谢

本项目基于 [leookun/cursor-byok](https://github.com/leookun/cursor-byok)，由 [leehainuo](https://github.com/leehainuo) 独立维护。感谢原作者及所有贡献者。

项目采用 [MIT License](./LICENSE)。原作者版权声明和完整许可文本见[第三方许可](./THIRD-PARTY-LICENSES.md)。
