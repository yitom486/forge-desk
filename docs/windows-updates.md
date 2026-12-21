# Windows x64 更新与发布

## 使用方式

在「工作区偏好」底部查看版本。未配置更新源的构建显示「本地构建 · 未启用在线更新」，不会发出更新请求。M4.3 和本地 Beta 2 用户仍需手动取得带正式配置的新包。

已配置的构建可选择「检查更新」或打开「启动检查」。默认关闭启动检查。发现新版本后点击「下载更新」，校验完成后再点击「重启并更新」。程序在确认和替换前都检查窗口、运行任务、审批、草稿、输入法组合、终端和写入状态。关闭其他窗口并保存编辑后可以重试。退出程序会丢弃尚未安装的暂存更新。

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

首次发布可省略 `--base`。输出目录中的通道子目录必须尚不存在。核对脚本打印的公钥与编译值一致，并核对目标 EXE 与 Cargo.toml 属于同一个版本。脚本只在本地生成文件。先部署通道目录下按 SHA-256 命名的 `.zst`，再一起切换 `windows-x64.json` 和 `windows-x64.sig`。保留尚在有效期内的旧包。清单自生成起有效 30 天，需要在过期前重新签发。服务端需直接返回文件，客户端拒绝重定向。

清单使用 Ed25519 对原始 JSON 字节签名。客户端校验通道、目标、有效期和版本优先级。当前 EXE 的摘要匹配基准且补丁更小时使用增量包，否则选完整包。下载中断、摘要不符、解压失败时停止更新。文件上限为 128 MiB，暂存目录位于 EXE 同目录，需要写权限和可用空间。

## 验证与恢复

```powershell
python scripts/test-update.py --base target/release/ForgeDesk-M4.3-windows-x64.zip --exe target/release/forge-desk.exe
```

测试需要本地 Rust 测试依赖和一份能产生较小补丁的旧包，也可以把旧 EXE 传给 `--base`。使用临时密钥、仅绑定回环地址的 HTTPS 服务以及测试客户端单独信任的临时证书。校验同版本不升级，再模拟旧版本下载，比较增量与完整还原结果。测试不执行下载的程序。

确认安装时复核新旧文件摘要，旧程序保存在同目录的 `forge-desk.previous-<UUID>.exe`。替换或创建新进程失败时会尝试还原。若在两次重命名之间断电，或新进程创建成功后崩溃，当前没有自动健康检查与恢复。退出所有进程、备份当前数据并确认库版本兼容后，可手动恢复同目录的旧程序。不要用旧库覆盖升级后新增的会话。
