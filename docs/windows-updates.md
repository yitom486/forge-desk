# Windows x64 和 Linux amd64 更新与发布

## 使用方式

在「工作区偏好」底部查看版本。未配置更新源的构建显示「本地构建 · 未启用在线更新」，不会发出更新请求。M4.3 和本地 Beta 2 用户仍需手动取得带正式配置的新包。

已绑定签名源的安装版默认在启动 3 秒后和之后每 6 小时检查一次，发现新版会在后台下载。关闭「自动更新」后仍可手动检查、下载。侧栏和设置会显示下载进度、估算速度和剩余时间，设置中的「更新日志」打开对应 GitHub 版本页。网络中断、超时、限流和服务器暂时故障最多尝试 3 次，失败后可手动重试。

下载完成后可选「重启并更新」或「空闲后更新」。预约只在本次运行有效，可在开始安装前取消。自动下载不会自行触发安装。更新需要单窗口，任务和排队编辑已结束，队列已处理，无待审批、表单、未保存草稿、附件或运行中的终端。已保存的已派发回执可以保留到重启后核对，发送仍暂停，应用不会自动重发。回执读取失败、尚未派发、确认或处理未完成、回复尚未完整保存时会阻止重启。在设置中点「去核对」可返回对应会话。手动重启受阻时会显示应用内提示，预约等待期间只更新状态说明。不会清空队列或自动提交草稿。重启前再次检查窗口，恢复当前工作区和会话。退出时会丢弃未安装的暂存包。

## Linux 安装版

0.1.5 及更早版本需先手动安装一次带签名更新源的 Debian 包。新版从同一通道读取 `linux-x64.json`、`linux-x64.sig` 和 `forge-desk_<版本>_amd64.deb`。正式版的程序路径为 `/usr/bin/forge-desk`。安装时由 [pkexec](https://polkit.pages.freedesktop.org/polkit/pkexec.1.html) 请求系统授权，需安装 polkit 并有桌面认证代理。应用不接收或保存密码。取消授权后继续使用当前版本。

安装程序接收签名清单、签名及包字节，在独立临时目录中重新核验版本、平台、有效期和包摘要，再交给 [dpkg](https://manpages.debian.org/stable/dpkg/dpkg.1.en.html) 安装。安装后核对可执行文件摘要和版本自检结果。授权期间如果重新出现任务或未保存内容，当前窗口保留，待手动重启。系统包安装失败、依赖缺失或自检失败时需通过系统包管理器处理，不会擅自降级。使用自建 HTTPS 服务时，将 Debian 包与下列命令生成的两个文件一起放入对应通道目录。

```sh
python3 scripts/build-update.py --deb "$DEB" --key "$KEY" --out "$OUTPUT"
python3 scripts/test-update.py --deb "$DEB"
```

## Windows 安装版

升级前退出所有访问同一数据目录的其他进程，备份 `%LOCALAPPDATA%\TurnForge\ForgeDesk\data` 及 `desktop.json`。M4.1 至 Beta 2 沿用 v11。更新程序拒绝清单中其他库版本。旧版可能不认识新的偏好字段。

## 给发布维护者

发布机使用 Python 3.11 以上、OpenSSL 3 和带 `--patch-from` 的 Zstandard CLI。用户电脑无需安装这些工具。每个版本先更新 Cargo.toml 与锁文件，再在仓库根目录构建。发布机将下列值注入 **编译环境**。

| 变量 | 内容 |
| --- | --- |
| `FORGEDESK_UPDATE_URL` | HTTPS 根目录，不含通道、账号、查询参数或片段 |
| `FORGEDESK_UPDATE_PUBLIC_KEY` | 32 字节 Ed25519 原始公钥的 64 位十六进制文本 |

预发布版本使用 `preview`，正式版本使用 `stable`。先完成最终 EXE 的 Windows 代码签名，再为该文件生成更新清单。清单签名与 Windows 代码签名各自独立。将私钥保留在发布机的独立受控目录，避免进入仓库、客户端或发布目录。下方 PowerShell 示例中的路径变量由发布方提供。

```powershell
cargo build --locked --release
python scripts/build-update.py --exe target/release/forge-desk.exe --base $PreviousExe --key $SigningKey --out $FreshOutput
```

首次发布可省略 `--base`。输出目录中的通道子目录必须尚不存在。核对脚本打印的公钥与编译值一致，并核对目标 EXE 与 Cargo.toml 属于同一个版本。脚本只在本地生成文件。先部署通道目录下按 SHA-256 命名的 `.zst`，再一起切换 `windows-x64.json` 和 `windows-x64.sig`。保留尚在有效期内的旧包。清单自生成起有效 30 天，需要在过期前重新签发。自建服务需直接返回文件。GitHub Releases 使用 latest/download 根目录及受限的 HTTPS 重定向。GitHub 预发布需另配可访问的预览源。

清单使用 Ed25519 对原始 JSON 字节签名。客户端校验通道、目标、有效期和版本优先级。当前 EXE 的摘要匹配基准且补丁更小时使用增量包，否则选完整包。增量下载、还原或摘要核验失败时回退到已签名清单指定的完整包。完整包核验失败则停止更新。文件上限为 128 MiB，暂存目录位于 EXE 同目录，需要写权限和可用空间。

## 验证与恢复

```powershell
python scripts/test-update.py --base target/release/ForgeDesk-M4.3-windows-x64.zip --exe target/release/forge-desk.exe
```

测试需要本地 Rust 测试依赖和一份能产生较小补丁的旧包，也可以把旧 EXE 传给 `--base`。使用临时密钥、仅绑定回环地址的 HTTPS 服务以及测试客户端单独信任的临时证书。校验同版本不升级，再模拟旧版本下载，比较增量与完整还原结果。测试不执行下载的程序。

确认安装时复核新旧文件摘要，旧程序保存在同目录的 `forge-desk.previous-<UUID>.exe`。替换或创建新进程失败时会尝试还原。旧进程在释放单实例锁后最多等待 45 秒。新版在窗口打开前退出时，旧进程核对新旧文件摘要，匹配后尝试还原并重新启动旧版。超时仍在运行时保留备份，不强制终止进程。断电或窗口打开后崩溃仍需手动恢复。退出所有进程、备份当前数据并确认库版本兼容后，可手动恢复同目录的旧程序。不要用旧库覆盖升级后新增的会话。
