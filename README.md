<div align="center">
  <img src="public/logo.png" alt="D2RHub" width="96" />
  <h1>D2RHub</h1>
  <p>暗黑破坏神 II：重制版的 Windows 多账号工具</p>
  <p>管理账号、启动游戏，按需添加识别统计和自动跟房。</p>
</div>

[下载安装](https://github.com/gjy991229/D2RHub/releases/latest) · [使用手册](docs/user-guide.html) · [更新记录](CHANGELOG.md)

**交流反馈 QQ 群：1070676143**

Mod 加工器随 Hub 安装和更新。LiteHub、BoHub、NullHub 可在应用内按需下载。[加工器源码](https://github.com/gjy991229/d2r-audio-mod)

## 本地数据与边界

主界面会记住账号的卡片或列表视图。新增账号会复制对应区服的游戏配置并默认启用覆盖。游戏尚未生成有效配置时，账号仍可创建，之后可在账号设置中启用覆盖。

账号、加密 Token、设置和统计存储在 `%APPDATA%\D2RHub`，日志位于程序旁的 `logs` 目录。Token 使用 Windows DPAPI 加密；程序不主动上传账号凭据，不读取或写入游戏内存，也不注入 DLL。

D2RHub 会使用进程、窗口、注册表、全局快捷键和按需启用的音频捕获能力。权限、联网范围、升级迁移及私密报告方式见 [安全政策](SECURITY.md)。公开反馈前请隐藏账号、Token、个人路径与日志中的隐私信息。

## 开发与贡献

首次运行桌面应用，需要在 Windows 上检出 D2rHub 和配套的 `d2r-audio-mod` 源码。`npm run tauri dev` 会先构建加工器，再启动应用。所需工具、配套提交和完整命令见[开发指南](docs/DEVELOPMENT.md#本地运行)。

- [架构说明](docs/architecture.md)：产品边界、代码分层与配置归属。
- [贡献指南](CONTRIBUTING.md)：修改原则、检查命令和提交流程。
- [发布指南](docs/release-workflow.md)：准备安装器、加工器和 Mod，校验后发布与补传。

源码、运行资源和构建产物分别维护。安装包、生成的 Mod、个人配置和发布凭据不提交到 Git；公开 CI 只做验证，发布由维护者显式运行本地工具。

## English

D2RHub is a local Windows tool for managing multiple Diablo II: Resurrected accounts, separate CN/Global installations, authentication, launch groups, and per-account settings. Optional extensions provide audio-based run tracking, room automation, desktop overlays, and Bongo Cat.

[Download](https://github.com/gjy991229/D2RHub/releases/latest), configure a game and save directory, then add and initialize an account. Account data stays on this computer. The Mod processor ships with Hub. Building the desktop app requires both source repositories. See the [manual](docs/user-guide.html), [changelog](CHANGELOG.md), [development guide](docs/DEVELOPMENT.md), and [security policy](SECURITY.md).

## 许可

项目有权授权的源码与原创素材采用 [MIT License](LICENSE)，第三方素材与商标见 [第三方声明](THIRD_PARTY_NOTICES.md)。D2RHub 是非官方第三方项目，与 Blizzard Entertainment 无隶属、授权或背书关系。

[报告问题](https://github.com/gjy991229/D2RHub/issues) · [参与讨论](https://github.com/gjy991229/D2RHub/discussions)
