# 打包与分发

打包用 [cargo-packager]，配置在 `crates/beacon/Cargo.toml` 的
`[package.metadata.packager]`。一套配置覆盖 macOS / Linux / Windows 的所有格式，
所以仓库里没有手写的 bundle 脚本。

```sh
cargo install cargo-packager --locked

cargo build --release -p beacon
cargo packager -p beacon --release --formats app,dmg   # macOS
bash scripts/prepare-appimage-launcher.sh              # Linux
cargo packager -p beacon --release --formats deb,appimage
cargo packager -p beacon --release --formats nsis      # Windows
```

产物落在 `target/release/`（带 `--target` 时落在 `target/<triple>/release/`）：
`Beacon.app`、`Beacon_0.1.0_aarch64.dmg`。

**`--formats dmg` 单独跑会把 `.app` 吃掉** —— 它把 app 挪进 DMG 之后不会再留一份。
想同时拿到两个产物就写 `--formats app,dmg`，CI 里也是这么配的。

## 图标

`assets/app-icon/` 是完整一套：`beacon.icns`（macOS）、`beacon.ico`（Windows）、
`icon-{16,32,64,128,256,512,1024}.png`（Linux hicolor 主题），图标入口是
`beacon-icon.svg`，它引用 `concepts/beacon-mascot-compact-v1.png`，将领航员、七辐舵轮
和指路灯放在白色圆角底板中。当前人物画稿是 PNG，SVG 负责底板与裁切。
`scripts/icons.sh` 从这一入口重新生成全部产物，需要 `rsvg-convert`、
`magick`，`.icns` 那步还需要 macOS 的 `iconutil`。

macOS 使用 `beacon-macos.svg` 引用同一图案，在 1024×1024 画布中居中放置
824×824 的图标主体，四周保留透明边距，使显示比例与系统应用接近。
只更新 macOS 图标时运行 `scripts/icons.sh --macos`；它直接按每个 ICNS 尺寸渲染，
不会重写 Windows ICO 或 Linux PNG。

每个尺寸都直接从包含原始 PNG 的 SVG 按目标尺寸渲染，避免从中间尺寸反复缩放。
新增人物细节时，需要同时检查小尺寸下舵轮与暖色指路灯的辨识度。

已验证：打出来的 bundle 里 `Contents/Resources/beacon.icns` 与
`assets/app-icon/beacon.icns` **字节一致**（sha256 相同）。

界面内的图标是另一回事，由 `beacon_ui::Assets` 在 `main.rs` 里注册，
包含 GPUI Kit 的默认图标以及设置页需要的额外图标。

Windows 的桌面和开始菜单快捷方式从 `beacon.exe` 读取图标。
`crates/beacon/build.rs` 在 Windows 目标构建时编译 `assets/packaging/beacon.rc`，
将 `beacon.ico` 的全部尺寸嵌入可执行文件；仅在打包配置中列出 `.ico` 不会完成这一步。
构建需要 Windows SDK 的资源编译器，缺少编译器会直接失败。
CI 与发布打包前运行 `scripts/check-windows-icon.py`，逐个校验嵌入图像与源 ICO 字节一致，
避免只检查到安装器图标而漏掉应用及快捷方式。

## 签名与公证

GitHub Actions 用 **Developer ID Application** 签署 Beacon 的 `.app` 和 `.dmg`。
在生成证书签名请求的 Mac 上导入 Apple 发放的 `.cer`，然后在「钥匙串访问 → 我的证书」
中找到带私钥的 **Developer ID Application**，右键导出为有密码的 `.p12`。可以在终端
运行 `security find-identity -v -p codesigning` 查看完整签名身份。

在仓库 **Settings → Secrets and variables → Actions** 下创建以下 **Secrets**。

| Secret | 值 |
| --- | --- |
| `APPLE_CERTIFICATE` | `.p12` 的 Base64 内容，用 `base64 -i /path/to/DeveloperID.p12 \| pbcopy` 复制 |
| `APPLE_CERTIFICATE_PASSWORD` | 导出 `.p12` 时设置的密码 |
| `APPLE_ID` | 有公证权限的 Apple 账户邮箱 |
| `APPLE_PASSWORD` | 为公证生成的[应用专用密码][apple-app-password] |
| `APPLE_TEAM_ID` | Apple Developer Team ID，即签名身份括号内的 ID |

在同一页面的 **Variables** 标签页添加仓库变量 `APPLE_SIGNING_IDENTITY`，值为完整的
`Developer ID Application: NAME (TEAMID)`。将 `.p12` 和导出密码保存在仓库之外。

配置后，从 **Actions → package → Run workflow** 手动运行，检查
`macos-arm64` 和 `macos-amd64` 的 **Notarize macOS disk image and app** 步骤。
工作流提交 `.dmg` 公证，把票据附到磁盘映像和用于自动更新的独立 `.app` 上，再生成更新
归档及其 Minisign 签名。手动运行只上传构建产物。发布标签要求完整的签名和公证配置。
完全未配置 Apple 凭据时，手动运行仍可生成未签名的 macOS 安装包。

公证步骤会先输出 Apple 的申请编号，再等待处理完成。等待时间受 GitHub Actions 的任务
时限约束。可用 `xcrun notarytool info <申请编号>` 和相应账户凭据查询已有申请的状态。

本地打包时，可在 `crates/beacon/Cargo.toml` 的 macOS 配置中设置钥匙串里的
`signing-identity`。

[apple-app-password]: https://support.apple.com/zh-cn/102654

**独立分发版不开 App Sandbox。** cargo-packager 对原生二进制总是传 `--options runtime`，只在配置了
`entitlements` 时才传 `--entitlements`，所以"不写 entitlements"就是保持不沙箱的全部操作。
这不是偷懒：Beacon 要读 `~/.kube/config`，还要在 PATH 上找 kubeconfig 的 `exec` 凭据插件
并把它作为子进程跑起来。商店版使用下面的独立构建流程，文件和子进程操作受沙箱限制。

## App Store Connect

正式标签发布 GitHub Release 后，`package` 工作流调用 `app-store.yml`，构建开启
`app-store` feature 的 ARM64 + Intel 通用应用，用商店证书签署 `.app` 和 `.pkg`，
通过 `xcrun altool --upload-package --wait` 上传并等待 Apple 处理。安装包同时保存在
Actions 的 `app-store-<版本>-attempt-<运行次数>` artifact 中，每次重跑分别保留安装包，
避免同名 artifact 冲突阻断重新上传。这个流程只上传构建，不自动提交审核或上架。
手动运行 `package` 仍只生成普通开发版产物。

手动运行 **App Store Connect** 工作流会构建并签署商店安装包，再使用 Apple 的服务
验证安装包和上传凭据，产物保存在 Actions 中。这个手动入口不会上传构建，适合首次配置
证书或轮换证书后验证流程。只有正式标签触发的发布才会执行上传步骤。
两个架构由独立任务并行编译，并分别保留二进制产物；后续签名或 Apple 校验失败时，
使用 Actions 的 **Re-run failed jobs** 可重试后续任务，无需重新编译已成功的架构。
手动验证也可填写 `binary_run_id` 复用先前构建：工作流会检查来源属于本仓库 main、
两个架构均构建成功、Rust 编译输入与版本完全一致，然后只重新打包和验证。

在 Xcode 的 Accounts → Manage Certificates 或 Apple Developer 网站创建
**Apple Distribution / Mac App Distribution** 和 **Mac Installer Distribution**，
将带有私钥的两个身份一起导出为有密码的 `.p12`。可用 `security find-identity -v`
查看两者，`-p codesigning` 会隐藏安装器身份。Developer ID 证书不能用于商店上传。

新增以下 GitHub Actions 配置，保留原有独立分发的 Apple 凭据。

| 类型 | 名称 | 值 |
| --- | --- | --- |
| Secret | `APP_STORE_CERTIFICATE` | 包含应用和安装器两个身份的 `.p12`，Base64 编码，无换行 |
| Secret | `APP_STORE_CERTIFICATE_PASSWORD` | 该 `.p12` 的导出密码 |
| Secret | `APP_STORE_PROVISIONING_PROFILE` | Mac App Store Connect 分发描述文件的 Base64 内容；所有商店构建必须配置，以支持 TestFlight |
| Variable | `APP_STORE_APP_IDENTITY` | `Apple Distribution: NAME (TEAMID)` 或 `3rd Party Mac Developer Application: NAME (TEAMID)` |
| Variable | `APP_STORE_INSTALLER_IDENTITY` | `3rd Party Mac Developer Installer: NAME (TEAMID)` |
| Variable | `APP_STORE_BUNDLE_ID` | 商店记录的套装 ID，当前为 `top.yoogo.Beacon`；未配置时使用普通版默认值 |
| Variable | `APP_STORE_APP_ID` | 商店记录的数字 Apple ID，当前为 `6835331590` |
| Variable，可选 | `APP_STORE_PROVIDER_ID` | Apple 账户属于多个 provider 时填写，使用 `xcrun altool --list-providers` 查询 |
| Variable | `APP_STORE_ENABLED` | 完成证书配置后设为 `true`，启用正式版本自动上传 |

上传复用 `APPLE_ID`、`APPLE_PASSWORD`（应用专用密码）和 `APPLE_TEAM_ID`。
账户需要有上传该 App 的权限。签名材料仅在临时钥匙串中导入，任务结束后删除。
发布流程要求每个商店构建都携带 provisioning profile，以避免上传成功后收到
`ITMS-90889`、导致构建无法用于 TestFlight。预检会在编译前检查描述文件有效期、
macOS 平台、Team ID 和完整 App ID；签名前还会检查分发证书是否在描述文件的授权列表中。
开发或 Developer ID profile 会被拒绝。

首次配置或更换分发证书时，在 [Apple Developer → Profiles](https://developer.apple.com/account/resources/profiles/list)
点击 **+ → Distribution → Mac App Store Connect**，选择 **Mac**、`top.yoogo.Beacon`
以及 `APP_STORE_APP_IDENTITY` 对应的分发证书，生成并下载 `.provisionprofile` 文件。
将该文件直接配置到 GitHub Secret（以下命令不会把内容打印到终端）：

```sh
base64 -i "$HOME/Downloads/Beacon_Mac_App_Store_Distribution.provisionprofile" | tr -d '\n' | gh secret set APP_STORE_PROVISIONING_PROFILE --repo yoogoc/beacon
```

打包脚本在签名前将它写入 `Beacon.app/Contents/embedded.provisionprofile`，并在签名校验后
确认文件仍然存在且内容一致。本地运行 `scripts/app-store.py preflight` 或 `package` 时，
通过 `--profile /path/to/profile.provisionprofile` 指定文件，也可使用同名 Base64 环境变量。
描述文件过期或证书轮换后，需要重新生成并更新 Secret；更换 Secret 不会修复已上传的构建，
需要重新打包上传。工作流会为重跑生成新的 `CFBundleVersion`。

商店版启用 `assets/packaging/app-store.entitlements` 中的 App Sandbox、网络客户端与
服务器权限（用于集群访问和端口转发）、用户选择文件读写及持久书签。请通过
**Kubeconfig sources → Add files / Choose folder** 授权配置位置，或粘贴自包含 YAML。
选择配置目录可同时授权目录中的证书等相对路径文件；直接输入路径不会授予沙箱访问权限。
书签保存于容器内的 `file-access.json`，在启动时恢复。系统 kubeconfig、登录 shell 环境、
外部凭据插件、kubectl / Helm 和终端功能不能沿用独立分发版的完整访问权限，需要在真实
商店签名构建中逐项验证。商店版不运行 GitHub 更新检查或安装器，更新入口打开 Mac App Store。

App Store Connect 的 App 记录必须与 `APP_STORE_BUNDLE_ID` 一致，版本号必须与正式发布的
`X.Y.Z` 一致。商店版与独立分发版统一使用 `top.yoogo.Beacon`。
Apple 处理完成后，在对应版本的“构建版本”中选择上传结果，再填写商店资料并提交审核。
原来的 `1.0` 页面需要先改为本次发布版本。重跑上传会使用新的 `CFBundleVersion`。

版权在 `crates/beacon/Cargo.toml` 的 `package.metadata.packager.copyright` 中配置，
当前为 `© 2026 Beacon Team`。`release.py` 每次更新版本都会将它写入
`NSHumanReadableCopyright`，Finder 的“显示简介”可以显示该文字。
App Store Connect 页面里的“版权”是独立商店资料，首次提交时填写 `2026 Beacon Team`
（Apple 自动加上 ©）；上传安装包不会替你修改这个字段。

2026-11-19 已完成真实验证：[ARM64/Intel 构建](https://github.com/yoogoc/beacon/actions/runs/44437056081)
均通过，[最终通用包验证](https://github.com/yoogoc/beacon/actions/runs/44441109905)成功导入两个
签名身份、验证 `.app` 与 `.pkg` 签名及版权字段，并获得 Apple 的 `VERIFY SUCCEEDED`
结果。商店套装 ID 为 `top.yoogo.Beacon`，数字 Apple ID 为 `6835331590`，自动上传已开启。
本次手动验证没有上传构建或提交审核。Apple 的唯一警告为 90889：缺少 provisioning profile，
因此不能用于 TestFlight；不影响 App Store 上传。

从 `1.4.60` 起，所有发行包的应用标识统一为 `top.yoogo.Beacon`，平台目录由
`beacon-updater::paths` 统一决定。首次启动会将旧配置、托管 kubeconfig、自定义图标、
主题、窗口状态和日志复制到新目录，并调整 JSON 中指向旧目录的内部路径。旧目录保留
作为备份；已有新目录时不会覆盖。复制失败会继续使用旧目录，并在下次启动时重试。

## 构建与打包分开执行

cargo-packager 只打包、**不构建**。先显式 `cargo build --release -p beacon`，再跑
cargo-packager。产物跟着**当前机器的架构**走 —— 本机是 arm64，DMG 名字里的 `aarch64`
就是它。

独立分发版按架构分别打包。商店版先编译两个 target，再用 `lipo` 合并到
`target/app-store/beacon`，由 `scripts/app-store.py` 使用相同的 cargo-packager 元数据打包。

## 两个会咬人的环境问题

**DMG 需要联网，而 SOCKS 代理会把它顶回来。** cargo-packager 打 DMG 时会去
raw.githubusercontent.com 下 `create-dmg`（pin 到某个 commit），缓存在
`~/Library/Caches/.cargo-packager/DMG/`。这台机器上 `all_proxy` 指向一个 SOCKS 代理，
而它调的 `curl` 不支持 —— **删掉缓存后实测复现**：

```
ERROR https://raw.githubusercontent.com/create-dmg/create-dmg/28867ba.../create-dmg:
      Connection Failed: Connect error: SOCKS feature disabled.
```

绕法（同样实测通过，重新下载并打包成功）：

```sh
env -u all_proxy -u ALL_PROXY cargo packager -p beacon --release --formats app,dmg
```

缓存命中之后不再联网，所以这个坑只在第一次、或者清过缓存之后出现。

**`license-file` 别指向不存在的文件。** `Cargo.toml` 里声明了 `license = "Apache-2.0"`，
但仓库里**没有 LICENSE 文件**。配置里因此没有 `license-file`；要发布的话这个得补上
（涉及版权署名，留给你定）。

## Windows 的 VC++ 运行库

`.cargo/config.toml` 为 `x86_64-pc-windows-msvc` 与
`aarch64-pc-windows-msvc` 启用 `-C target-feature=+crt-static`，将 VC++ 运行库
静态链接进应用。Windows 构建应显式指定 `--target`，让这些参数只作用于目标代码，
构建脚本和过程宏仍按宿主配置编译：

```sh
cargo build --locked --release -p beacon --target aarch64-pc-windows-msvc
cargo packager -p beacon --release --target aarch64-pc-windows-msvc --formats nsis
```

x64 构建将 target 换成 `x86_64-pc-windows-msvc`。如果环境设置了 `RUSTFLAGS`
或 `CARGO_ENCODED_RUSTFLAGS`，它会覆盖配置文件中的参数，必须同时保留
`-C target-feature=+crt-static`；共享 CI 在 `-D warnings` 之外显式保留此参数，
并在原生 Windows ARM64 runner 上执行构建和测试。

发布工作流在打包前用 `scripts/check-windows-runtime.ps1` 调用 MSVC 的
`dumpbin /DEPENDENTS`，发现 `VCRUNTIME`、`MSVCP`、`CONCRT` 或 `VCOMP` DLL 依赖
就拒绝生成安装包，避免构建机器已安装运行库而掩盖问题。Windows 系统 DLL 仍由操作系统提供。

旧版若启动时提示缺少 `VCRUNTIME140.dll`，可先安装微软官方的
[ARM64 VC++ 运行库](https://aka.ms/vc14/vc_redist.arm64.exe)（原生 ARM64 应用）或
[x64 VC++ 运行库](https://aka.ms/vc14/vc_redist.x64.exe)（x64 应用），再启动 Beacon。
这些链接来自[微软的运行库下载文档](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist)。

## `.deb` 的 depends 不是自动推出来的

cargo-packager **不探测 `.deb` 依赖**，只写配置里的 `depends`，不配就产出一个
"能装、跑不起来"的包 —— 两种失败里更难查的那种。配置里列的是
`.github/actions/linux-deps` 里那些 `-dev` 包的运行时对应物。

没有列 `libssl`：Cargo.lock 里只有 `openssl-probe`（纯 Rust），没有 `openssl-sys` ——
kube 走的是 rustls。也没有列 Vulkan 驱动（`mesa-vulkan-drivers` 之类）：那是用户机器上
显卡驱动的事，`libvulkan1` 这个 loader 才是应用自己的依赖。

## CI：标签发布与手动打包

`.github/workflows/package.yml`，矩阵是 mac / windows / linux × amd64 / arm64。

打包触发限定在 **push `v*` tag、以及手动 dispatch**。push 到 main 不会自动构建、打包或发布。
其他分支和 PR 运行 `.github/workflows/ci.yml`；发布标签和手动打包通过可复用的同一 CI 工作流执行检查。

发布流程：

1. `prepare` 校验版本并生成本次构建版本。
2. `checks` 与 `package` 并行：前者执行发布脚本测试、格式检查、Clippy，以及 macOS / Linux / Windows 构建和测试；后者将同一个版本写入各平台的 Cargo.toml 和 Cargo.lock，再构建和打包。
3. `release` 必须等待全部检查和正式版平台打包成功，才创建草稿、上传产物并公开发布。已公开的同名 Release 不允许被重跑覆盖。

CI 使用显式的 `.github/ci-profile.toml`，关闭 debug 构建的优化与调试符号，保留断言、溢出检查和全部构建 / 测试目标。普通 `cargo run` 与正式包继续使用 workspace 的原有 profile。
Linux amd64 打包任务在同一次 Cargo 构建中编译应用与更新验证器。发布阶段取回该任务已经安装的 `cargo-packager` 和已编译的 `verify-update`，避免再次安装 Rust、编译签名工具和验证器；工具 artifact 与 `beacon-*` 安装包分别下载，工具不会进入 Release 资产或更新清单。

GitHub 的 Actions cache 只能从当前分支 / 标签或默认分支恢复；不同发布标签的缓存不能直接互用。保持 main 推送不自动构建时，首次运行的新标签可能仍需冷编译。上述优化减少检查的编译工作，并让检查与打包重叠，而不是依赖标签之间的缓存命中。

| 触发 | 版本 / 标签 | GitHub 发布状态 |
| --- | --- | --- |
| push main | 保留源码版本 | 不触发构建或发布 |
| push `vX.Y.Z` 标签 | `X.Y.Z`，必须与源码版本完全一致 | 全部平台打包成功后发布正式 Release，标记 Latest |
| 手动 dispatch | 同样生成唯一的 `X.Y.Z-dev.<GITHUB_RUN_NUMBER>` | 只上传 Actions artifact，不发 Release |

`Cargo.toml` 的 `[workspace.package].version` 是版本唯一来源。若源码版本为正式的
`X.Y.Z`，手动构建使用 `X.Y.(Z+1)-dev.<编号>`；若已设置 `X.Y.Z-dev.0`，
CI 保留该开发目标并使用运行编号替换 `dev.0`，不把构建编号提交回仓库；
重跑同一次工作流沿用同一编号。编号可能有空缺，不影响排序。
应用启动日志、界面版本及安装包都从这次修改后的 Cargo 版本读取；各个 workspace crate 的
锁定版本同步修改，第三方依赖的版本与校验和保持不变。
macOS 的 `assets/packaging/Info.plist` 同步生成：`CFBundleShortVersionString` 使用数字版本
（例如 `0.2.0`），`CFBundleVersion` 将运行编号编码为递增的数字版本，`BeaconVersion` 保留完整版本。
应用界面与 DMG 文件名仍使用 `0.2.0-dev.101`。
Debian 安装包使用 `0.2.0~dev.101`，使开发版的包版本低于 `0.2.0` 正式版；
Linux AppImage、Windows 安装包文件名及应用内版本继续使用完整 SemVer。
Release 说明记录完整提交 SHA、工作流链接和实际提供的平台产物，便于反馈和定位问题。

### 版本规则与正式发版

Beacon 在历史 `0.x` 阶段采用以下项目约定：

| 变化 | 示例 | 版本选择 |
| --- | --- | --- |
| 兼容的修复、小幅优化 | 修复 Shell、日志或布局问题 | `0.2.0 → 0.2.1` |
| 新功能，或需要说明的不兼容变更 | 新资源视图、配置格式变化 | `0.2.1 → 0.3.0` |
| 核心流程稳定，开始承诺升级兼容性 | 配置迁移、主要操作与平台支持已有明确保证 | `1.0.0` |

从 `1.0.0` 起，兼容修复升 patch，兼容的新功能升 minor，不兼容的配置 / 行为或平台支持变化升 major。
同一轮包含多种变更时取最高级别；代码重构或依赖升级本身不决定大小版本。

假设正在开发 `0.2.0`，确认可发布后：

```sh
# 同时更新 workspace、Cargo.lock 中的本地 crate 版本与 macOS 版本元数据。
python3 scripts/release.py set 0.2.0

# 检查修改并提交。main 推送不会触发构建。
git diff -- Cargo.toml Cargo.lock assets/packaging/Info.plist
git add Cargo.toml Cargo.lock assets/packaging/Info.plist
git commit -m "chore(release): prepare 0.2.0"
git push origin main

# 在同一提交上创建正式标签，触发完整检查、打包与发布。
git tag -a v0.2.0 -m "Beacon 0.2.0"
git push origin v0.2.0
```

创建标签时应仍在准备版本的同一提交上；标签触发后会执行完整检查与打包。
如需在正式发布前验证安装包，可先在 Actions 中手动运行 package 工作流。
`v0.2.0` 配 `0.2.0-dev.0` 或 `0.2.1` 会在准备阶段失败。
本地版本脚本需要 Python 3.11 或更新版本；CI 固定使用 Python 3.12。

正式发布后，继续开发修复版或功能版时设置新的目标，例如：

```sh
python3 scripts/release.py set 0.2.1-dev.0
git add Cargo.toml Cargo.lock assets/packaging/Info.plist
git commit -m "chore(release): start 0.2.1 development"
git push origin main
```

需要开发安装包时，在 Actions 中手动运行 package 工作流，生成 `0.2.1-dev.<编号>` 的 artifact；
开发新功能时将目标改成 `0.3.0-dev.0`。每次正常 push 无需手动修改版本。
正式发布说明中还应补充本轮用户可见的变化、已知问题，以及需要用户执行的迁移步骤。
历史 `main-<SHA>` Release 不会被本流程修改；首次正式发布前 GitHub 上可能仍显示旧的 Latest，
首次 `vX.Y.Z` 正式发布后由新版本接替。

发布脚本的本地验证：

```sh
python3 -m unittest discover -s scripts/tests -p 'test_*.py' -v
```

下表的"状态"一律指**在本机验证到哪一步**；各平台当前的 CI 结果以 GitHub Actions 为准。

| 矩阵项 | runner | 格式 | 本机验证到哪 |
| --- | --- | --- | --- |
| macos-arm64 | `xcode-27` | app, dmg | 打包 + 挂载 DMG + 从 bundle 启动，连上集群出界面 |
| macos-amd64 | `xcode-27` 上交叉编译 | app, dmg | 同上（Rosetta 下启动），产出 `Beacon_0.1.0_x64.dmg` |
| linux-amd64 | `ubuntu-24.04` | deb, appimage | **没验过** |
| linux-arm64 | `ubuntu-24.04-arm` | deb, appimage | **没验过** |
| windows-amd64 | `windows-2022` | nsis | **没验过**（没有 Windows 机器） |
| windows-arm64 | `windows-11-arm` | nsis | **没验过** |

Intel mac 用**交叉编译**而不是申请 Intel runner：macOS SDK 两个架构都能出，而 Intel
runner 正在退役。本机实测过这条路 —— 产物落在 `target/x86_64-apple-darwin/release/`，
所以工作流里的上传路径统一用 triple 目录。

macOS CI 与发布打包通过 `.github/actions/macos-sdk` 固定使用 Xcode 27.0 / macOS 27.0 SDK，
同时准备 GPUI 编译着色器需要的 Metal 工具。`DEVELOPER_DIR` 与 `SDKROOT` 显式传给后续构建，
缓存按工具链版本隔离；构建后校验 Mach-O 中实际记录的 SDK 与最低系统版本。
Metal 工具准备会实际执行编译器检查；下载完成后清理工具查找缓存并等待组件可用，
最多重试三轮。若仍不可用，输出组件诊断并停止构建，避免把下载成功误当成安装就绪。
SDK 升级保留 `MACOSX_DEPLOYMENT_TARGET=11.0`，与安装包的最低系统版本配置一致。
`xcode-27` 镜像当前仍标记为预览，Xcode 27.0 本身使用正式版本，详情见
[GitHub runner 工具链清单](https://github.com/actions/runner-images/blob/main/images/macos/xcode-27-arm64-Readme.md)。

macOS CI and release packaging pin Xcode 27.0 and the macOS 27.0 SDK, prepare the Metal
compiler, and isolate caches by toolchain version. Every binary's recorded SDK and deployment
target are checked before packaging. The deployment target remains macOS 11.0.
Metal preparation verifies that the compiler executes, clears cached tool lookups after downloading,
and waits for component availability, with up to three attempts. Persistent failures print component
diagnostics and stop the build.

CI 先用矩阵里的 target 显式执行
`cargo build --locked --release -p beacon --target <triple>`，再把同一个 target 传给 cargo-packager。
打包工具固定为本机已验证的 cargo-packager 0.11.8。
macOS 打包遇到 `hdiutil: create failed - Resource busy` 时，通过
`scripts/retry-macos-packaging.py` 等待 5 秒、10 秒后重试，最多执行三次打包，
保留每次日志。只有磁盘映像创建时的这一占用错误会重试；签名、权限及其他错误立即失败。
重试仅运行打包命令，不会重新编译应用，也不会卸载其他磁盘映像。
Linux 的 DEB 单独读取发布脚本生成的配置，以适配 Debian 的 `~dev` 排序；AppImage 仍从 Cargo 元数据读取配置。
构建步骤**不放在 cargo-packager 的 hook 里**：hook 在 Unix 上过 `sh`、在 Windows 上过
`cmd.exe`，没有一个 hook 字符串能在两边都正确展开 `--target`。

**开发版对 `unproven: true` 的打包平台允许失败。** 已验证的 macOS 打包失败、任意平台的
共享 CI 构建或测试失败，都会阻止发布。正式版不允许任何打包平台失败，确保不会把缺少平台安装包的版本标成 Latest。
某个平台验证成功后应将它的 `unproven` 改成 `false`。

**两个 arm64 runner label 我在这台机器上没法验证。** `ubuntu-24.04-arm` 和
`windows-11-arm` 是 GitHub 较新提供的；如果仓库拿不到它们，那两项会以"找不到 runner"失败，
而不是构建失败 —— 这两种失败看起来很像，别混。

**AppImage 的 `APPIMAGE_EXTRACT_AND_RUN: 1` 是从姊妹项目 roam 抄过来的**：linuxdeploy 要
挂载自己的 AppImage 来运行，没有 FUSE 就死在 `std::logic_error` 里，让它解压而不是挂载能
绕开。该设置已在 `v1.4.59` 的两个 Linux CI 打包任务中验证。

## 已验证 / 未验证

**已验证**（本机，arm64 macOS，cargo-packager 0.11.8）：

- `cargo build --release -p beacon` 之后
  `cargo packager -p beacon --release --formats app,dmg`，产出 `Beacon.app` 与 11.9 MB 的
  `Beacon_0.1.0_aarch64.dmg`；
- 初始 `0.1.0` 构建的 Info.plist 包含 `CFBundleName=Beacon`、`LSMinimumSystemVersion=11.0`、
  `LSApplicationCategoryType=public.app-category.developer-tools`；
- bundle 里的图标与 `assets/app-icon/beacon.icns` 字节一致；
- DMG 能挂载，里面有 `Applications` 符号链接和 `Beacon.app`；
- **从 bundle 启动能开窗口**，连上 k3s 集群并列出 Pod（arm64 与 Rosetta 下的 x86_64 都试过）；
- 交叉编译 `--target x86_64-apple-darwin` 打包通过，产出 12.5 MB 的 `Beacon_0.1.0_x64.dmg`。

`v1.4.59` 的六个平台打包任务和更新清单签名验证全部通过。两个 macOS 架构均完成
Developer ID 签名、Apple 公证和票据附加。下载的 DMG 及自动更新归档解压后的 App
通过 `codesign --verify`、`stapler validate` 和 `spctl --assess`，Gatekeeper 结果为
`Notarized Developer ID`。[发布记录](https://github.com/yoogoc/beacon/releases/tag/v1.4.59)

`v1.4.60` 的[完整发布流水线](https://github.com/yoogoc/beacon/actions/runs/44445247573)全部通过。
已下载检查两个 macOS 架构的 DMG 与自动更新归档：应用标识均为 `top.yoogo.Beacon`，
版本为 `1.4.60`，签名团队与公证验证通过，版权为 `© 2026 Beacon Team`。
GitHub Release 含 22 个文件，更新清单包含 8 个已签名目标。App Store Connect 已成功
接收并处理 `1.4.60 (2.15.1)`，Apple 返回 `VALID_BINARY` / `VALID`；尚未提交审核。
TestFlight 仍因未配置 provisioning profile 而不可用，Apple 警告编号为 90889。

**未验证**：

- Linux 与 Windows 安装包的本机安装、启动和运行验证。
- `.deb` 的 `depends` 列表是从构建依赖推出来的，**没有在干净的 Debian 系统上装过**。

[cargo-packager]: https://github.com/crabnebula-dev/cargo-packager


## 自动更新 / Automatic updates

Settings → Updates enables automatic checks by default, with automatic downloads
initially off. When enabled, one background check starts at startup, then checks run every hour. The macOS
Beacon menu and the Windows/Linux application menu also provide **Check for updates**.
Checks and downloads use the system proxy by default (macOS / Windows OS settings,
or proxy environment variables); an explicit global proxy or Direct mode overrides it.
Automatic check failures are logged quietly; manual checks show errors in Settings.
Downloads support cancellation and retry. Stable
releases are the default; Development must be chosen explicitly. Only newer SemVer
versions are offered. Manual builds after a formal `X.Y.Z` use `X.Y.(Z+1)-dev.N`; an
explicit `X.Y.Z-dev.N` workspace keeps its existing development baseline.

设置 → Updates 默认自动检查，自动下载初始关闭。启用时，启动后立即在后台检查一次，随后每小时
检查；macOS 系统菜单、Windows/Linux 应用菜单提供手动检查入口。检查与下载默认使用系统代理
（macOS / Windows 系统设置或代理环境变量）；显式配置的全局代理或 Direct 模式优先。
自动检查失败仅记录日志，不显示错误；手动检查失败会在设置页显示错误。
下载可取消和重试。默认 Stable，可主动切换 Development，不会自动降级。
正式版本之后的手动构建使用下一 patch 的开发版本号，避免开发版被当前正式版
的 SemVer 顺序遮住。

Installation always asks for restart confirmation. Every workspace window is
checked for unapplied YAML/Data changes, creation drafts and saves/creation operations in progress.
Return to editors opens the affected tab. Active Shell/Exec and port forwards are
reported before restart. Restart never reconnects clusters automatically.

安装始终需要确认重启，会检查所有工作区窗口中尚未应用的 YAML、Data、创建草稿和
进行中的保存或创建操作，允许返回对应编辑器。确认框说明活动 Shell/Exec 和端口转发会
停止。重启后保持不自动连接集群、不自动打开资源页面。

| Installation / 安装形式 | Update / 更新方式 |
| --- | --- |
| macOS `.app` | Signed `.app.tar.gz`, replace in a writable application folder and reopen; restore the previous app if replacement fails / 签名归档，替换失败恢复原应用 |
| Windows NSIS | Signed installer, visible passive installation to the existing directory and reopen / 签名安装器，保留可见的安装进度 |
| Linux AppImage | Signed raw AppImage, replace and reopen / 签名文件，替换后重启 |
| `.deb`, source or portable binary | Check and open the package download; install with the system package manager / 检查并提供下载入口，由包管理器安装 |

A helper waits for Beacon's exit lock before installation and verifies the
package again. On macOS it runs from the installed, signed app bundle.
Downloaded bytes are streamed to a temporary file and verified with
Minisign; partial, oversized and invalid downloads are removed. `update.json` is
also signed. Error text is selectable/copyable in Settings; checks and installation
results are recorded in App Logs. Failed installation reopens the existing app.

独立辅助进程等待主应用释放退出锁，安装前再次验签。macOS 从已安装的签名应用包内启动该进程。更新包流式下载到临时文件，
取消、长度错误、验签失败时移除临时产物。更新清单 `update.json` 同样签名。设置页
错误可选中复制，检查与安装结果写入 App Logs；安装失败会重新打开原应用。

### Signing setup / 签名配置

Generate a long-lived key with the pinned packager, outside the repository. Keep
the private key and its password backed up securely; do not regenerate them for
each release. Existing clients trust the public key embedded at build time.

在仓库外生成长期使用的密钥，安全备份私钥和密码，不要每次发布都重新生成；已有
客户端只信任构建时内置的公钥。

```sh
cargo install cargo-packager --version 0.11.8 --locked
cargo packager signer generate --path /secure/location/beacon-update.key
```

Configure these GitHub repository Secrets / 配置以下仓库 Secrets：

- `BEACON_UPDATE_PUBLIC_KEY`: contents of `beacon-update.key.pub` (packager's base64 text) / 公钥文件原文。
- `BEACON_UPDATE_PRIVATE_KEY`: contents of `beacon-update.key` / 私钥文件原文。
- `BEACON_UPDATE_PRIVATE_KEY_PASSWORD`: key password / 私钥密码。

The publishing workflow refuses missing signing keys, signs platform packages,
assembles and signs `update.json`, then verifies all signatures with the same
public key embedded in the clients. Formal releases require all six platform
packages; development releases can omit failed unproven targets, whose clients
will report that no package is available. Everything is uploaded to a draft
before publication. Source builds use the public key in
`assets/packaging/update-public-key` and offer manual package installation;
release builds must use the matching GitHub Secret. Manual unsigned workflow
runs only produce artifacts and never publish an updater feed.

发布流程缺少密钥时停止发布；签名平台包和清单后，用客户端内置公钥验证全部产物，
最后统一上传草稿再发布。正式版本要求六个平台齐全，开发版本允许缺少失败的平台，
对应客户端显示无可用更新包。本地源码构建使用仓库里的公钥，可检查更新并提供
手动安装入口；正式构建验证 GitHub Secret 与仓库公钥一致。未配置签名的手动
工作流只生成产物，不发布更新清单。

Versions before the first updater-enabled release must be upgraded manually once.
此前没有自动更新功能的版本，需要手动安装一次带自动更新的新版本。

The repository maintainer's encrypted key is stored outside the checkout at
`~/.local/share/beacon/update-signing/beacon-update.key` (directory mode 700,
key mode 600). Its password is stored in macOS Keychain, service
`dev.beacon.update-signing`, account `yoogoc/beacon`. Keep a separate secure backup
of the key and password; GitHub Secrets cannot be read back. Only the public key
is committed. Do not replace it casually: existing clients still trust it.

维护者的加密私钥位于仓库外的 `~/.local/share/beacon/update-signing/beacon-update.key`，
目录权限 700，私钥权限 600。密码存入 macOS Keychain，服务名
`dev.beacon.update-signing`，账户 `yoogoc/beacon`。请另行安全备份私钥与密码，
GitHub Secrets 无法读回；仓库只提交公钥。不要随意替换公钥，已有客户端仍信任它。
