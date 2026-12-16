<p align="center"><img src="todo-board-icon.png" width="88" height="88" alt="桌面待办图标"></p>

<h1 align="center">桌面待办 · Todo Board</h1>

<p align="center"><strong>手上的待办，和 Agent 正在做的事，放在同一个桌面角落。</strong></p>
<p align="center">Windows 10 / 11 · x64 &nbsp; / &nbsp; Rust + Win32 &nbsp; / &nbsp; 免安装、纯本地</p>
<p align="center"><a href="https://github.com/etonlin/todo-board/releases/latest"><strong>下载 Windows 版 ↓</strong></a> &nbsp;·&nbsp; <a href="#怎么用">快速上手</a> &nbsp;·&nbsp; <a href="#开发与验证">从源码构建</a></p>

![浅色的雾清玻璃与深色的石墨侧栏：待办、已依附对话和最近 Agent 会话](docs/preview.svg)
<p align="center"><sub>双主题界面示意 · 示例任务，不包含真实对话</sub></p>

## 下载与升级

从 [最新 Release](https://github.com/etonlin/todo-board/releases/latest) 的 **Assets** 下载 `todo-board.exe`，双击运行。不需要 WebView2、Node.js 或 .NET，也不会自动开机启动。升级时先从托盘退出旧版，再打开新版；原有待办、关联和设置会保留。

## 怎么用

看板上半区是自己的待办，下半区是未依附的近期 Agent 会话。会话原地显示标题和来源，不必在多个客户端之间切换来确认哪些任务已经结束。

| 想做什么 | 操作 |
| :--- | :--- |
| 新增或修改待办 | 点右上角 **＋**，或点已有待办的文字，直接在原行输入。`Enter` 保存，`Esc` 取消。 |
| 将对话归到某件待办 | 把对话拖到待办上。每件待办可以挂多个对话；点已依附对话的**状态圆点**可解除。 |
| 确认已看到结果 | 左键点对话**标题或来源图标**，圆点变灰。它不会改变原对话或关联，重启后也会记住；同一轮改名或更新进度不会取消。检测到新的开始或结束时，才会恢复相应状态色。 |
| 归档或恢复 | 点待办左侧的垃圾桶归档。右键打开「归档待办」可恢复，恢复时不会自动重挂旧对话。 |
| 移动、调整宽度或外观 | 拖六点手柄移动，拖任一侧边缘调整宽度。右键「设置」可切换主题、字号和行间距。 |
| 暂时收起 | 单击六点手柄或按鼠标中键；单击托盘图标找回。收到新的开始或结束记录时会自动显示，**不抢键盘焦点**。 |

**状态一眼可辨：** 🔴 执行中 · 🟢✓ 已完成、未确认 · 灰点：已确认，或暂停／中断／等待审批／状态不明。已依附的对话始终保留，不参与补位。未依附的红点和绿点全部显示，不受四条限制；两者合计不足四条时，才按最近活动时间用灰点补足。单击绿点对话的标题或来源图标后，它会变灰，只在有空位且足够近期时继续显示。列表超过屏幕工作区后可用滚轮查看。

## 支持哪些 Agent

| 来源 | 从哪里读取 | 支持范围 |
| :--- | :--- | :--- |
| **Codex Desktop** | `CODEX_HOME`（默认 `%USERPROFILE%\.codex`） | 增量读取 JSONL、会话索引和本地 SQLite 投影，并支持没有独立 JSONL 的桌面会话。不支持普通 ChatGPT 对话。 |
| **DeepSeek Harness Desktop** | `DSH_HOME`（默认 `%USERPROFILE%\.dsh`） | 读取纯文本及 Zstandard 压缩的 v4 会话，忽略子 Agent。共享同一目录的其他 DSH 客户端写入的主会话也可能显示。 |
| **Claude Desktop · Code** | `CLAUDE_CONFIG_DIR`（默认 `%USERPROFILE%\.claude`） | 读取本地带 Desktop Code 来源标记的主会话，不支持 Chat、Cowork 或只存在云端的会话。连续 15 分钟无日志进展的运行中会话会变灰。 |

**隐私与边界：** 看板只读本机会话记录，不需要插件或登录，不回写日志，不保存对话正文，也不发网络请求。状态以客户端写入的记录为准，未落盘的审批或其他变化不能及时识别。待办、归档、设置和「已处理」标记保存在 `%LOCALAPPDATA%\TodoBoard\state.json`。

## 开发与验证

在 Windows x64 上安装 Rust **MSVC** 工具链和 Visual Studio C++ Build Tools（含 Windows SDK），然后在仓库根目录运行：

```powershell
cargo build --release --locked
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
py smoke-windows.py target/release/todo-board.exe
```

生成的单文件在 `target/release/todo-board.exe`。Windows 冒烟测试需要有 Explorer 托盘的桌面环境，只使用临时数据和模拟会话，不接触真实待办。`cargo test installed_ -- --ignored --nocapture` 是可选的本机格式检查，只输出数量。应用和托盘图标已嵌入，无需携带 [ICO 文件](todo-board.ico)。
