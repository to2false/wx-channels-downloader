## 项目脚本

- 在 Apple Silicon Mac 上运行 `./scripts/package-macos`，构建内置下载和代理服务的 Rust 客户端，在 `target/dist/` 生成本机签名的 `视频号下载器.app` 和 ZIP 分发包。
- 运行 `./scripts/test-engine`，验证 Rust 下载队列、视频识别、权限检测、回环代理转发和异常退出恢复。无需安装外部下载引擎。
- 运行 `./scripts/test-local-download`，通过 NSH 在临时用户目录验证权限引导、只读识别缓存、视频选择与下载、直链下载、记录清理和正常退出。使用 Python 3 提供本机测试文件，不接管系统代理。默认使用 PATH 中的 `nsh`，可通过 `NSH_BIN` 指定路径。
