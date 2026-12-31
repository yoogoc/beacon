# Beacon 使用指南

[返回中文 README](../README.zh-CN.md) · [English README](../README.md)

## 连接与工作区

Beacon 从系统 kubeconfig 和已添加的本地来源枚举上下文，启动时不会连接任何集群。
点击侧边栏的集群名称，或在命令面板中输入 `ctx` 选择上下文进行连接。
连接成功后工作区保持空白，直到选择一个资源类型。

在应用设置中选择 **Kubeconfigs**，进入 **Kubeconfig sources** 管理页。
**Add source** 支持文件（可一次选择多个）、目录以及粘贴 YAML；先点 **Preview contexts**
检查来源和认证方式，勾选需要显示的 context，再确认添加。解析和预览不会执行凭据插件或连接集群。

系统来源继续遵循 `KUBECONFIG` 的合并顺序，未设置时使用 `~/.kube/config`，原有别名和集群设置继续有效。
新增文件各自独立解析，目录内的文件也保持独立；同名 context 通过来源与文件区分。
应用设置的 **Workspace → Context sources** 提供 **Source groups**（默认）与
**Source labels** 两种侧栏样式；选中预览卡片后点击 **Save changes**，全部窗口同步更新。
来源分组可折叠，标签样式在每行右侧显示来源；只有一个有效来源时隐藏来源标题与标签。
悬停 context 可以查看来源、完整文件路径和 API Server。
文件中的证书、token 文件和相对凭据命令路径按 kubeconfig 所在目录解析。
粘贴配置如包含相对文件引用，需要指定 **Base folder**，或改用嵌入证书数据。

来源可重命名、启停、重新加载、更换位置和移除。文件与目录每两秒在后台检查变化；
错误只影响对应来源或目录内的文件。已有会话始终使用连接时的配置快照，更新、禁用或移除来源
不会自动重连或断开；手动重连会使用当前启用来源的配置。kubectl Shell 与文件传输回退使用同一份快照。
移除引用来源不会删除原文件，移除粘贴来源会删除 Beacon 保存的副本；错误信息均可选择和复制。

集群树位于标签页外，当前集群展开其资源导航。
**Cluster** 分组位于最前；`networking.k8s.io` 放在 **Network**，
`admissionregistration.k8s.io` 放在 **Config**。
自定义资源按 API Group 收在 **Custom resources** 下；搜索仍可匹配完整的资源名称和 API Group。

EKS ARN 上下文显示可读的集群名称与 EKS 标识。悬停可查看区域、账号和原始上下文；
命令面板同时搜索短名称和原始 ARN。底部显示当前集群名称、API Server 返回的 Kubernetes 版本和连接状态。

右键集群：

| 操作 | 行为 |
| --- | --- |
| **Disconnect** | 停止该集群的 Watch、Shell 和端口转发，保留资源标签页与命名空间范围。 |
| **Reconnect** | 重新认证、发现资源并刷新服务端版本，在新连接上恢复标签页。Shell 和端口转发需要重新打开。 |
| **Cluster settings…** | 设置别名、图标、连接代理和指标来源。 |

点击底部 **watches** 可查看资源类型、命名空间、选择器、缓存对象数和订阅者数；
点击 **clusters** 可查看连接状态、API Server、标签页、Watch 和端口转发，并切换集群。
这些面板查看现有状态，不会新增 Watch。

## 标签页与布局

标签页与窗口标题共用一行。彩色六边形标识集群，打开资源后标签显示为 `集群名 / 资源类型`。
当前标签页始终显示关闭按钮，其他标签页在鼠标悬停时显示。分屏后，每个窗格有独立的标签栏。

点击资源类型会复用同一集群、同一类型的标签页。右键 **Open in new tab** 可再打开一个视图，
并带入当前命名空间范围。每个标签页分别保留资源类型、命名空间、筛选、选中项和详情状态。

`⌘T` / `Ctrl+T` 新建当前集群的标签页；尚未选择集群时打开集群选择器。
`⌘W` / `Ctrl+W` 关闭当前标签页，`Ctrl+Tab` 和 `Ctrl+Shift+Tab` 切换标签页。
分屏时，这些操作作用于当前聚焦的分屏。
没有标签页时，`⌘W` / `Ctrl+W` 会弹出退出确认框；关闭主窗口也会先确认。
选择 **Cancel** 保留窗口与连接，选择 **Quit** 退出应用。设置、日志和快捷键窗口中的关闭快捷键仅关闭对应窗口。
选择集群本身会切换到已有标签页，或在尚无标签页时创建一个。

右键标签页可选择 **Split right — side by side**（左右分屏）或 **Split down — stacked**（上下分屏）。
分屏在对应方向打开当前资源的独立视图，沿用命名空间、名称搜索、Label 与属性筛选；
此后各视图独立操作，支持继续嵌套分屏。`⌘⌥→` / `Ctrl+Alt+→` 向右分屏，
`⌘⌥↓` / `Ctrl+Alt+↓` 向下分屏。拖动分隔线调整大小，关闭最后一个标签页会移除空分屏。
点击任一分屏，左侧资源导航和底部状态栏随该分屏切换；普通资源点击复用该分屏内同集群、同类型的标签页。

拖动标签页可在标签栏内排序；拖到另一分屏的中间可合并到其标签组，
拖到四周边缘可移入新分屏，松开前显示目标位置。
右键 **Move to new window** 或将标签页拖出应用窗口，可拆出独立窗口。
拖动独立窗口中的标签页到主窗口的标签栏 / 分屏，可重新合并；也可右键 **Move to main window**。
移动保留原视图的筛选、选中项、详情、YAML 编辑内容和 Pod 工具。
独立窗口支持相同的分屏操作，移走或关闭其最后一个标签页后自动关闭该窗口。
关闭独立窗口只关闭其中的标签页，关闭主窗口仍先确认退出应用。

标题栏的侧边栏按钮可折叠 / 展开集群树。拖动右侧分隔线调整宽度，重新展开时保留当前窗口中的宽度。
资源详情位于列表右侧，Pod 工具位于列表下方，两者都有独立的拖拽分隔线。

所有工作区窗口共用集群连接，相同资源与范围的订阅共享 Watch；断开 / 重连同时作用于这些窗口。
后台标签页继续接收资源更新，但暂停 Age 的每秒刷新和指标轮询。
关闭标签页释放订阅，空闲 Watch 在 30 秒宽限期后关闭；集群连接仍保留。

## 本地终端

独立分发版支持在工作区运行本机命令。连接集群后，点击资源工具栏的 **本地终端**，
或在命令面板中选择 **新建本地终端**。也可以右键集群，从菜单中为它打开终端。
终端默认在下方分屏打开，空间不足时打开为同一窗格的新标签页。Pod 的 **Shell** 仍在容器中运行。

每个终端使用独立的临时 kubeconfig，只包含启动时的 context 及其关联配置。切换资源页或切换集群
不会改变已有终端的目标，也不会切换系统的默认 context。单选命名空间时，新终端默认沿用该选择。
多选、选择全部或右键集群时使用 context 的默认命名空间，未配置时为 `default`。
终端标签栏的 **＋** 会沿用当前终端启动时的 context 和命名空间。

在 **设置 → 工作区 → 本地终端** 中可以关闭 **沿用单选的命名空间**，也可以修改 **启动命令**。
留空使用系统默认 Shell，或填写 `/bin/zsh -l`、`pwsh.exe -NoLogo`、`k9s` 等命令。
路径包含空格时需加双引号。Beacon 直接启动程序，不展开变量或管道。命令以明文保存在本机，
请勿填写密码或令牌。更改只影响之后打开的终端。

终端栏显示启动时的目标。Shell 初始化脚本可能改写 `KUBECONFIG`，程序参数也可以覆盖默认目标。
操作前可运行 `kubectl config current-context` 和 `kubectl config view --minify` 核对。
终端命令以当前用户权限执行，不经过 Beacon 的资源修改确认。

终端随标签页移动，进程退出后保留输出和退出码。断开或重连会在确认后结束受影响的本地终端。
需要继续时点击 **重新打开**，Beacon 不会自动重跑启动命令。

## 命名空间与列表筛选

新视图默认使用 kubeconfig 上下文中的命名空间，没有配置时使用 `default`。
命名空间选择器中，点击名称会单选并关闭菜单；点击复选框可组合多个命名空间。
取消最后一项后切换到所有命名空间。多选使用各命名空间自己的 Watch，适用于只有命名空间级权限的账号。

名称搜索可与命名空间范围、Label 和资源属性筛选一起使用。

所有资源列表都提供 **Labels: All** 筛选菜单。可勾选当前命名空间范围内的 `key=value`，
多个勾选项需要同时满足；也可输入 [Kubernetes 标签选择器](https://kubernetes.io/docs/concepts/overview/working-with-objects/labels/#label-selectors)，
点击 **Apply** 或按 Enter 应用，例如 `app=web,environment in (production,qa)`。
支持 `=`、`==`、`!=`、`in`、`notin`、`key`（存在）和 `!key`（不存在）。
**Clear labels** 只清除 Label 筛选，命令面板的 **Clear filter** 清除所有列表筛选。
无效选择器会显示可复制的错误提示并保留之前的筛选。
每个标签页独立保留筛选，切换命名空间和资源 Watch 更新时继续生效。

不同资源的属性筛选如下：

| 资源 | 属性筛选 |
| --- | --- |
| Pod、Deployment | Status |
| Service | Type |
| Ingress | Class |
| PersistentVolumeClaim | Status、Volume、Access Mode、Storage Class、Volume Mode |
| Secret | Type，包含当前范围内的自定义类型 |
| CustomResourceDefinition | Scope，列表也显示 Scope 列 |

Pod 列表以实心圆表示普通容器、空心圆表示 Init 容器，颜色对应状态。
悬停标记可查看容器名称、当前状态与就绪情况。
列表首次加载时显示骨架行；Watch 返回首批数据或连接出现故障后结束等待。

**Columns** 菜单选择显示列，Name 始终保留。拖动表头可调整列顺序，拖动列边缘可调整列宽；
列显示、顺序、宽度和排序自动保存到本地，分别作用于各集群的每种资源类型。
切换命名空间、重新打开标签页或重启应用后继续使用保存的布局；**Restore defaults** 恢复默认列与排序。

**Saved filters** 将当前命名空间范围、名称搜索、Label、资源属性筛选和排序保存为有名称的组合。
输入名称并点击 **Save**，同名组合使用 **Replace** 更新；点击保存的名称立即应用，**Remove** 删除本地组合。
菜单支持搜索。组合按集群和资源类型隔离，应用时清空列表多选，避免沿用之前的批量删除目标。

## 详情与 Owner 导航

资源详情提供 **Overview / YAML / Events**。Overview 垂直展示元数据及资源的 Spec / Status；
较大的对象使用可展开区块。容器详情涵盖端口、Requests / Limits、探针、环境变量、挂载、
安全设置与运行状态，并分别展示普通、Init 和临时容器。

YAML 打开时按当前集群的设置折叠字段，初始默认折叠 `metadata.managedFields` 和 `status`。
点击行号旁的箭头可展开，切换详情标签页后保留手动展开状态。

名称和命名空间只在详情头部显示。Labels 与 Annotations 每行使用 `key=value`，
超过五项时默认收起其余项。Overview 的值可选中和复制。
错误提示也可拖拽选中后通过 `Cmd+C`（macOS）或 `Ctrl+C`（Windows / Linux）复制；
右键选择 **Copy** 可复制完整提示，包括被截断的内容。底部集群状态可右键复制连接详情。

点击有颜色的 Owner 值可跳转并定位到对应资源。Pod 的 Owner 为 ReplicaSet 时，
先显示 ReplicaSet，再异步读取并显示它的 Owner；读取失败或无权限时保留原链接。

支持的资源还提供独立的 **Related** 标签页，不占用 Overview 的空间：

| 资源 | 关联列表 |
| --- | --- |
| Deployment | ReplicaSets 及其 Pods |
| ReplicaSet、StatefulSet、DaemonSet、Job、ReplicationController | 直接控制的 Pods |
| CronJob | Jobs 及其 Pods |
| Service | EndpointSlices 及其引用的 Pods |
| EndpointSlice | 端点引用的 Pods |
| PersistentVolumeClaim | 在卷配置中引用该 PVC 的 Pods |

关联列表首次打开时加载并订阅实时更新，支持名称搜索和 **Refresh**；点击资源行可跳转并定位对应资源。
工作负载按控制者 UID 解析，Service 的 Pod 按 EndpointSlice 的 targetRef 解析并去重，PVC 按同命名空间内的卷引用解析。
外部 IP 端点没有 Pod 引用时不会生成 Pod 链接。无列表权限时显示可复制的错误信息。

## Pod 日志、Exec、Shell 与端口转发

从 Pod 行的右键菜单打开 **Logs / Exec / Shell**。它们在独立的底部面板显示，
可切换面板标签页、调整高度或关闭。关闭右侧资源详情不会关闭底部工具面板。

日志工具栏支持搜索容器、选择普通 / Init / 临时容器、切换 **Previous** 与 **Timestamps**。
**Search logs** 对当前保留的日志逐行进行不区分大小写的关键字搜索，仅显示匹配行并高亮匹配位置。
**Copy** 复制当前搜索结果；**Download** 下载所选容器完整的可用日志，可选择文件夹和文件名，下载不受搜索过滤影响。

**Pause follow** 暂停自动滚动，日志仍持续接收；**Resume follow** 和 **Latest** 滚动到最新匹配行并恢复跟随。
手动向上滚动时保留阅读位置。**Wrap** 开启自动换行，关闭时可使用横向滚动条查看长行。
日志缓存保留最近 50,000 行，搜索和复制作用于当前缓存。

Shell 支持交互输入、终端颜色和窗口尺寸变化。默认命令尝试 bash，再回退到 sh；
也可以填写自定义命令。终端聚焦时，Escape 等按键交给容器里的程序处理。

集群拒绝 WebSocket 升级时，Exec 和 Shell 会自动使用本机 `kubectl`，
沿用所选上下文、命名空间和容器。将 `kubectl` 放在 Beacon 的 PATH 上才能使用该兼容路径。
Shell 回退使用本地 PTY，关闭面板会结束子进程。

WebSocket 和 SPDY 的权限要求可能不同，权限预检结果也可能不完整；
最终行为以服务端授权结果为准。SOCKS5 代理不支持 kubectl 的 SPDY 回退。
Pod 右键菜单也可转发已声明端口到 localhost；转发在切换页面后继续运行，断开集群时停止。

## 创建、修改与删除资源

资源列表每行最右侧的 **Actions**（省略号）与右键菜单提供相同的操作及权限判断。
右键菜单按类型提供适用的操作：Pod 的容器工具、工作负载的重启 / 扩缩容、
ConfigMap / Secret 的 Data，以及 YAML、复制名称、删除等通用操作。
菜单中的操作始终指向右键时的对象。权限预检发现操作不被允许时，会禁用并显示原因；
无法获取或不完整的规则不会替代服务端的最终授权检查。

**Create** 打开当前类型与命名空间的 YAML 模板：
`Validate` 使用服务端 dry-run 检查，`Create` 创建新对象并打开详情。
每次提交一个资源，已有同名对象会被拒绝；自定义资源需填写其 Schema 要求的字段。

资源详情与创建资源的 YAML 编辑器支持语法高亮与 **Format**，默认不自动换行，长行可横向滚动；
顶部 **Wrap lines** 可切换自动换行，切换详情标签页时沿用当前选项，并保留草稿与撤销记录。
校验状态以单行展示；**…** 工具菜单提供字段补全、字段说明、重新加载 Schema 与可复制的 Schema 详情。
本地校验默认关闭，可在 **… → Local validation** 为当前编辑器启用；字段补全和说明不受影响。
启用后的 Schema 结果仅作警告提示，语法错误单独标识；关闭会清除提示并停止后台校验。
本地 Schema 提示不作为保存前置条件；YAML 仍需可解析，资源内容的最终校验以 API Server 的响应为准。
默认通过 Patch 保存修改的字段，
校验资源 UID 和版本，并在保存前展示差异。版本冲突会保留草稿；点击
**Review latest** 可将本地改动合入最新资源，重新审阅后确认保存。
保存按钮右侧的下拉菜单可选择 **Patch (recommended)** 或 **Server-Side Apply**；左侧执行当前方式的保存。
默认使用 Patch，Server-Side Apply 由服务端检查字段所有权；只有真正的
所有权冲突才显示冲突字段、Field Manager 和强制应用选项。

勾选行或表头复选框后，选择 **Delete selected**。
确认框以可滚动的表格列出每个目标的命名空间和名称。
搜索及类型筛选会从选中集合移除隐藏项；删除携带 UID 前置条件，避免删除同名的新对象。
成功的目标清除选中，失败项保留并显示错误。

## 多 Pod 日志聚合

Deployment、ReplicaSet、StatefulSet、DaemonSet 的操作菜单提供 **View aggregated logs**，
使用该工作负载的 Label 选择器及命名空间。Pod 列表工具栏的 **Aggregated logs…**
沿用当前 Label 筛选和命名空间范围；没有 Label 时需要先输入选择器并点击 **Apply**。

日志逐行附带 `[namespace/pod:container]` 前缀和时间戳。新副本自动加入；容器重启或 Pod 重建后重新跟踪日志。
可选择全部普通容器或一个容器名称，支持 **Previous**、搜索高亮、暂停跟随、跳到最新和自动换行。
**Copy** 复制当前搜索结果；**Download…** 选择文件夹后建立独立子目录，
为当前可读取的各个 Pod / 容器保存完整日志，下载不受搜索过滤影响。
部分日志读取失败时保留其他来源的结果并显示错误；**Apply selector / retry** 重新读取选择器和日志。

## 部署历史与回滚

Deployment 的操作菜单提供 **Deployment history**，打开独立 **History** 详情页。
展示控制器保留的 ReplicaSet 版本、镜像、创建时间及当前版本；旧版本可能已按 `revisionHistoryLimit` 清理。
**Refresh** 重新读取版本列表，Deployment 的 Updated / Ready / Available 副本及条件随 Watch 更新。

选择旧版本的 **Compare / roll back…** 先读取当前 Deployment，再展示 Pod 模板的 YAML 差异。
点击 **Confirm and roll back** 后才提交回滚，保留当前副本数等模板之外的设置。
预览后对象被替换或修改时提交会被拒绝，需要刷新并重新检查差异。
没有 Patch 权限时仍可通过 **Compare revision…** 查看差异。

## 临时调试容器

运行中的 Pod 操作菜单提供 **Debug container…**。填写唯一容器名称、镜像、目标容器和 Shell 路径，
选择 **Restricted**（默认）或 **Baseline** 安全配置。
**Create and open terminal** 创建临时容器，等待其运行后打开终端。
镜像需要包含指定 Shell；Restricted 配置使用非 root 用户，镜像也需要支持该用户。
临时容器写入 Pod 后无法单独删除，条目随 Pod 删除；关闭对话框结束终端会话。
需要 `pods/ephemeralcontainers` 的 Patch 权限及 Pod Exec 权限，服务端仍执行最终授权和安全策略检查。

## 网络链路与资源对比

Ingress、Service、EndpointSlice、Pod 的操作菜单提供 **Network paths**，打开独立 **Network** 详情页。
按实际引用显示 **Ingress → Service → EndpointSlice → Pod**，点击存在的节点可跳转定位。
提示缺失资源、空端点、未就绪端点、Selector 不匹配及端口配置问题；资源读取失败时显示错误，避免把无权限误判成资源缺失。
链路反映当前资源配置，不执行网络连通性测试。

资源操作菜单的 **Compare resource…** 打开只读对比窗口。
选择已连接集群、目标命名空间和名称，点击 **Compare** 读取双方资源并显示 YAML 差异。
可切换并排 / 统一视图，按需包含 Status 和运行时 Metadata；默认忽略这些字段及命名空间差异。
Secret 值默认遮盖，用摘要保留差异判断；只有点击 **Reveal values** 才显示原值。
此窗口没有保存或同步资源的操作。

## ConfigMap、Secret 与 TLS

ConfigMap 和 Secret 的 **Data** 页使用可搜索的 Key 列表，选择 Key 后查看和编辑值。
宽面板左右展示，窄面板上下展示；列表按可见区域渲染，编辑器和语法分析按需加载。
支持自动识别内容格式、语法高亮、代码折叠和拖拽调整编辑器高度。
编辑区默认不自动换行，长行可横向滚动；**Wrap lines** 可切换自动换行，切换 Key 时沿用当前选项。
非 UTF-8 数据只展示描述，不通过文本输入框修改。
Secret 值默认遮盖，揭示后才能保存；未修改的值在提交时保持原样。
**Delete key** 将整项 Key / Value 标记为待删除，**Restore key** 可撤销，文本和二进制值均支持。
修改和删除统一通过 **Save** 审阅差异后提交；取消审阅会保留草稿。
删除 Key 时使用带版本校验的 Patch，确保显式删除整项数据。
Data 保存与 YAML 使用相同的 Patch / Server-Side Apply 选择、版本校验和审阅流程。

`kubernetes.io/tls` 类型的 Secret 还会在 Overview 解析 `tls.crt` 中的证书链，显示：

- 主题、签发者、有效期与是否过期。
- 签名算法、公钥算法、密钥强度和扩展。
- 指纹及公钥 PEM。

此视图不读取或展示 `tls.key`。过期判断是时间检查，不代表证书链信任或主机名验证。

`kubernetes.io/service-account-token` 类型的 Secret 提供专门展示：

- Overview 显示注解中的 ServiceAccount 名称和 UID，名称可直接跳转；显示 Token 是否已填充，以及集群提供的最后使用日期、失效标记。
- Data 优先列出 `token`、`namespace`、`ca.crt`，默认隐藏值；**Reveal** 后进入 **Details**，也可切换 **Raw value** 编辑原值。
- Token 展示 JWT 签发者、Subject、Audience、ServiceAccount 身份、签名算法声明、签发 / 生效 / 到期时间及绑定对象；完整 Header 与 Claims 可展开查看，**Copy token** 复制解码后的 Token。
- `ca.crt` 展示 CA 证书束的主题、签发者、有效期、算法、公钥和扩展；`namespace` 可跳转到对应命名空间。其他 Key 继续使用原值编辑器。

JWT 仅在本机解码展示，不验证签名或认证有效性；缺少 `exp` 时显示 **No expiry claim**。
时间声明未过期不代表凭据可用，实际认证还涉及签名、受众、绑定对象等检查，见 [Kubernetes ServiceAccount 凭据说明](https://kubernetes.io/docs/concepts/security/service-accounts/#authenticating-service-account-credentials)。
切换详情与原值视图、隐藏与再次揭示都会保留草稿，保存仍需审阅 Diff 并进行版本校验。
控制器补全或更新数据时，未编辑的 Data 页自动刷新；有本地修改时保留草稿。

## 应用与集群配置

macOS 的入口为系统菜单栏 **Beacon → Settings…**；
Windows / Linux 点击左上角的 **☰**，选择 **Settings…**。
`⌘,` / `Ctrl+,` 和命令面板的 **Open settings** 打开同一窗口。

在 **外观 → 应用图标** 中选择原版、暮色灯塔、潮汐舵轮或晨光领航员，也可以点 **选择图片…** 导入 PNG、JPEG、WebP 或 ICO（最大 8 MB，宽高各不超过 4096 像素）。点 **保存更改** 后生效。
自定义图标保存在本机，非正方形图片会补透明边距。切回预设后仍可重新选择上次导入的图标。点击垃圾桶并保存即可移除本地副本，原图不受影响。
图标用于 Windows 和 Linux X11 的窗口以及 macOS 程序坞。安装包和快捷方式的图标保持不变。

可选择 Light、Dark 或命名的自定义主题。自定义主题可配置常规 / 等宽字体及字号，
以及文字、背景、按钮各状态等颜色。颜色填写 Hex，空值继承基础主题。
保存新的名称可保留另一份主题；保存后应用到已打开窗口，并在下次启动时恢复。

偏好存放在平台配置目录。macOS 为
`~/Library/Application Support/top.yoogo.Beacon/settings.json`；
`themes/` 保存独立的主题 JSON，`icons/` 保存导入的集群 SVG 和应用图标 PNG。
从 `1.4.60` 升级后首次启动会自动复制旧配置并调整内部路径，旧目录保留为备份；
新目录已有配置时优先使用新配置。**Open config folder** 可定位目录。文件使用原子替换写入，Unix 上仅当前用户可访问。

全局代理支持使用 kubeconfig / 环境默认值、Direct，以及 HTTP / HTTPS / SOCKS5 URL。
集群代理可覆盖全局配置，或选择 **Use global proxy** 继承。
显式代理覆盖 `NO_PROXY`；Direct 绕过 kubeconfig 和环境中的代理。
这些设置也应用到凭据插件和 kubectl 回退，不修改原始 kubeconfig 或应用进程的全局环境。

右键集群的 **Cluster settings…** 可设置别名、预设图标或导入 SVG、代理和 Metrics Source。
别名与图标立即生效，原始上下文名称仍用于识别集群。
连接与指标配置在下次连接时生效；**Save and reconnect** 立即重连并保留资源标签页。

集群设置的 **YAML folding** 列出默认折叠字段，勾选表示打开 YAML 时折叠，取消全部勾选则默认全部展开。
可勾选 Labels、Annotations 和 Spec，也可用 **Add field** 添加点分字段路径，
例如 `spec.template.spec.containers`；列表内的字段路径适用于每个列表项。
**Remove** 移除规则，**Restore defaults** 恢复默认设置。规则按集群单独保存在本地，
**Save** 后下次打开资源 YAML 时生效，无需重连，不改动已打开编辑器的手动折叠状态或内容。

指标默认来自 **Kubernetes Metrics API**，也可选择 **Prometheus** 或 **Disabled**。
Prometheus 配置包含 Base URL、可选 Bearer Token 和四组 Pod / Node CPU / 内存查询：

| 查询 | 返回值 | 必需标签 |
| --- | --- | --- |
| Pod CPU / 内存 | CPU 为核数，内存为字节 | `namespace`、`pod` |
| Node CPU / 内存 | CPU 为核数，内存为字节 | `node` |

查询应返回 Instant Vector。如果 Prometheus 包含多个集群，需自行加入集群选择器。
**Test metrics source** 使用所选代理验证查询后再保存。

## 命令面板、快捷键与应用日志

`⌘K` / `Ctrl+K` 打开命令面板：

| 前缀 | 内容 |
| --- | --- |
| 无 | 当前类型的资源对象 |
| `@` | 资源类型，含 CRD |
| `#` | 命名空间，切换到单一命名空间 |
| `ctx` | 集群 |
| `>` | 命令 |

**Help → Keyboard shortcuts**、`F1` 或面板中的 `> keyboard`
打开可搜索的快捷键指南，列出当前平台的按键、功能和焦点行为。

macOS 使用 **View → App logs**，Windows / Linux 使用左上角的 **☰ → App logs**；
也可按 `⌘⇧L` / `Ctrl+Shift+L`，或选择面板的 **Open app logs**。
日志使用独立窗口，重复打开会聚焦已有窗口，无需连接集群。
Beacon 启动时和持续运行期间每 24 小时会在后台清理应用日志，按文件名中的 UTC 日期保留当天和此前 29 天的日志。
支持搜索、Warn + Error / Error 筛选、暂停 / 继续、复制筛选后的行和打开历史日志目录。
窗口跟随当天最新日志文件，后台读取最多 1 MiB 尾部、保留最近 5,000 行；关闭后停止轮询。
