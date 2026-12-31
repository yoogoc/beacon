# Beacon 本地终端设计

**状态**　独立分发版已接入，使用说明见[本地终端](USAGE.md#本地终端)。工作区打开的本地终端在用户电脑上运行，默认使用发起操作时的集群连接。Pod 右键菜单里的 Shell 继续在容器内运行。

## 从资源列表到命令行

在生产集群选中 `payments`，点击工具栏的 **本地终端**。Pod 列表保留在上方，下方出现 `生产 / 本地终端` 标签，焦点直接进入命令行。用户输入 `kubectl get pods` 即可查询该命名空间，无需提前切换系统 context。

在上方切到预发集群，已有终端仍显示生产集群。再次点击上方的 **本地终端**，下方新增预发会话，生产会话中的 `kubectl logs -f` 继续运行。系统终端的默认 context 始终不变。

### 入口与位置

- 资源工具栏、集群右键菜单、命令面板共用“新建本地终端”动作。工具栏和命令面板使用聚焦窗格，右键使用被点击的集群。选择目标后即锁定连接标识和代次，异步启动完成时不重新读取前台选择。
- 默认在来源窗格下方分屏，占可用高度约 40%。再次打开时优先复用该窗格对应的终端分屏，每次新建独立标签。分屏已移走、关闭或空间不足时，在来源窗格新增标签。移动和合并沿用工作区现有操作。
- 终端栏的 **＋** 从当前终端的启动目标新建会话，沿用其初始命名空间，使用最新启动命令。按钮提示包含目标名称。资源工具栏的 **本地终端** 始终以该资源页为准。
- 已断开的集群先提示连接，不回退到系统默认集群。首次版本不做无集群的通用命令行。
- 标签沿用集群图标与别名，始终写明“本地终端”。终端栏显示“启动时”及真实 context 和命名空间。悬停查看来源、API Server 主机和端口。两个来源有同名 context 时直接显示来源，必要时补充主机或端口。不得用终端输出的标题替换这些信息。
- 终端获得焦点后，Ctrl+C、Esc、Tab 等交给终端。复制、粘贴、查找、字体缩放、历史滚动、输入法和窗口缩放沿用 Pod Shell。首版不新增全局快捷键。

### 新会话的命名空间

| 发起位置 | 默认命名空间 |
| --- | --- |
| 资源页单选一个命名空间，且启用沿用选项 | 该命名空间 |
| 多选、全部、无命名空间范围，或关闭沿用选项 | context 原有命名空间，未配置则为 `default` |
| 右键集群 | context 原有命名空间，未配置则为 `default` |
| 当前终端的 ＋ | 当前会话创建时的命名空间 |

多选时不取第一项，也不自动附加 `-A`。资源页后续变更不会写入已打开的终端。终端内手动切换命名空间不反向修改资源页。

## 设置 → 工作区 → 本地终端

| 设置 | 默认值 | 行为 |
| --- | --- | --- |
| 启动命令 | 系统默认 | 单行输入，支持程序路径、带引号的参数及空参数。可选常用 Shell 或手动填写 |
| 沿用单选的命名空间 | 开启 | 仅影响从资源页新建的终端 |

macOS、Linux 优先使用有效的登录 Shell，找不到时尝试 `/bin/sh`。Windows 按顺序探测 `pwsh.exe`、`powershell.exe` 和 `cmd.exe`。工作目录为用户主目录。示例包括 `/bin/zsh -l`、`/bin/bash --noprofile --norc`、`"C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo`。也可以直接启动交互式程序，如 `k9s`。程序退出后保留输出和退出码。

保存时检查引号、空程序和路径格式。按平台解析为程序及参数数组，保留 Windows 路径中的反斜杠。直接启动程序，不隐式套用 `sh -c`，不展开变量、管道或通配符。需要脚本时显式选择解释器及脚本路径。只接受用户在本机设置中保存的命令，资源、注解及 kubeconfig 内容不能拼入启动命令。保存不试跑，修改只影响之后的新会话。启动命令可能以明文保存，避免填写凭据。

设置缺省时兼容旧版。`settings.json` 使用以下字段，空字符串表示系统默认。

```json
{
  "local_terminal": {
    "command": "",
    "inherit_namespace": true
  }
}
```

## 每个终端独享 kubeconfig

1. 以来源限定的 `ClusterId` 和当前连接代次找到已连接的 `ClusterSession`。使用该连接认证时的有效快照，读取真实 `context_name()`。别名、EKS 短名、带来源前缀的内部 ID 都不能用于选择 context。
2. 从快照中选出目标 context、关联 cluster、被引用的 user。允许合法的匿名 context。保留已解析的证书路径、tokenFile、凭据插件及其环境、TLS 和代理设置。引用不存在、目标服务器与连接不符、快照不可读时，停止启动并提示重新连接。
3. 写入独立副本的 `current-context` 和初始 namespace。每个会话使用独立的私有临时目录和文件，路径可安全用作单个 `KUBECONFIG` 条目。Unix 目录权限 0700，文件 0600，Windows 使用当前用户私有目录和受限 ACL。文件可写，支持用户在终端里执行 `kubectl config set-context --current`。
4. 在 PTY 子进程环境中设置 `KUBECONFIG=<该副本的绝对路径>`，并传入合适的 `PATH`、`TERM` 与 `COLORTERM`。不修改 Beacon 进程环境、不共享可写的连接快照、不向 Shell 注入命令、不执行全局 `kubectl config use-context`。创建副本不依赖已安装 kubectl。
5. 自定义集群代理写入副本的 `proxy-url`，凭据插件保留已准备的代理环境。直连模式将目标 API 主机加入子进程的 `NO_PROXY` 和 `no_proxy`，合并已有值。避免将集群代理强加给终端内的 git、curl 等所有工具。分别验证直连、自定义、环境代理和绕过规则。
6. 启动前再次核对连接代次。仅在进程成功创建后开放输入。失败时立即释放临时目录，展示“重试”和“打开设置”，自定义启动命令失败时不静默换用其他程序。

**边界**　该机制设定进程启动时的默认目标。Shell 初始化文件可能重写 `KUBECONFIG`，命令行参数也能覆盖默认值。本地程序使用当前用户权限，能访问该用户有权访问的其他文件。终端内的操作不会经过 Beacon 的 YAML 审阅或确认。若启动目标与预期不符，可用 `kubectl config current-context` 和 `kubectl config view --minify` 核对，并检查 Shell 初始化文件。遵循 Kubernetes 的 [kubeconfig 选择规则](https://kubernetes.io/docs/concepts/configuration/organize-cluster-access-kubeconfig/) 和 [kubectl 配置写入规则](https://kubernetes.io/docs/reference/kubectl/generated/kubectl_config/)。

## 生命周期

- 切标签、移窗、分屏、网络暂断和来源刷新均保留会话。隐藏时保持有界历史，降低重绘频率。启动、输入、退出均按终端 ID 路由，旧会话事件不能写入新标签。
- Shell 自行退出后只读保留画面，显示退出码和 **重新打开**。每次重新打开都要有明确的用户操作，不回放输入或自动重跑自定义命令。
- 关闭活动标签、主动断开、重连、更换连接和退出应用前，按影响范围合并确认，列出将结束的本地终端。取消时保持原会话。主动重连后保留已结束的标签，用户可在新连接上重新打开。
- 确认后停止输入，关闭 PTY，并在有界等待后回收受控子进程和进程组。验证 Unix 前台作业和 Windows 作业对象的清理。已经提交给 API Server 的操作可能继续，脱离终端独立运行的进程也可能继续。
- 子进程结束后释放私有文件。异常退出时，下次启动只清理 Beacon 私有目录内、确认无活动所有者的遗留项。应用不持久化终端内容、原始命令历史或凭据，不将这些内容写入应用日志。Shell 自身历史由用户配置管理。

## 实施顺序

1. **验证配置与进程。** 从 [sources/export.rs](../crates/beacon-kube/src/sources/export.rs) 提取选择单个 context 的纯逻辑。保留导出时内联凭据的原行为，本地终端跳过内联以支持令牌轮换。基于 [connection.rs](../crates/beacon-kube/src/connection.rs) 的已准备快照生成独立文件，避免将整个多集群配置暴露给终端。
2. **复用终端能力。** 从 [kubectl.rs](../crates/beacon-kube/src/kubectl.rs) 提取与 kubectl 无关的 PTY 读写、尺寸和退出处理。新增 `ClusterSession::local_terminal`，复用 [terminal.rs](../crates/beacon-kube/src/terminal.rs) 的输入和事件接口，补充本地进程退出码。保持 Pod WebSocket 和 SPDY 回退路径独立。本地终端不检查 `pods/exec` 权限。阻塞操作留在 Tokio 工作线程，通过 [Bridge](../crates/beacon-ui/src/bridge.rs) 更新 GPUI。
3. **接入工作区。** 在 [app.rs](../crates/beacon-ui/src/app.rs) 中增加独立的本地终端标签类型，拆分 [TerminalView](../crates/beacon-ui/src/terminal.rs) 的通用网格和容器工具栏。同步覆盖标签标题、导航、移窗、断连和退出保护。设置沿用 [settings.rs](../crates/beacon-ui/src/settings.rs) 和 [工作区设置页](../crates/beacon-ui/src/preferences/workspace_page.rs)，补齐英文和简体中文。
4. **验证分发差异。** 独立分发版验证 macOS、Linux、Windows。Mac App Store 版须在真实签名沙箱下验证程序、凭据引用和 PTY 可用性，见 [打包说明](PACKAGING.md)。在验证前单独控制商店版入口。
5. **NSH 分支适配。** 若在 `codex/nsh-rewrite` 落地，沿用相同的 Rust 配置裁剪和 PTY 逻辑。新建原生本地终端入口，复用 `ShellSession`、`TerminalView.tsx` 与退出保护，接入 `state/tabs.ts` 的独立目标。TSX 只传连接标识、代次和命名空间，启动命令从本机设置读取，凭据内容留在 Rust。

## 首版验收

| 场景 | 预期 |
| --- | --- |
| 系统配置选中 dev，Beacon 打开 prod | 新终端的 `kubectl config current-context` 返回 prod，系统配置逐字节不变 |
| 两个来源同名、同一来源多个 context、EKS 别名 | 每个终端仅含目标 context，API Server、身份和代理与对应连接一致 |
| 同一集群开两个终端，在一个里修改 namespace | 另一个终端、资源页、Pod Shell 和连接快照不变 |
| 单选、多选、全部、关闭沿用选项 | 结果符合上表，后续切换页面不改变已启动的终端 |
| 修改启动命令、带空格路径、缺少程序、缺少 kubectl | 已有会话不变。仅新会话使用新命令。错误可恢复，缺少 kubectl 不影响普通 Shell 打开 |
| 启动期间断开、取消关闭、移窗、退出、崩溃后再次启动 | 无意外重跑，活动会话不被误删，受控进程与临时文件得到回收 |
| 本地模拟 API 与 PTY | 验证中文、粘贴、Ctrl+C、Esc、全屏程序、窗口尺寸、输出背压与退出码。禁止依赖真实集群或个人凭据 |
