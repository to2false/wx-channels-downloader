## 项目脚本

- 在 Apple Silicon Mac 上运行 `./scripts/package-macos`，构建不含 Go 引擎的 Rust 客户端，在 `target/dist/` 生成本机签名的 `视频号下载器.app` 和 ZIP 分发包。
- 运行 `./scripts/test-engine`，使用两个正式版本验证安装、升级、失败恢复、回退、离线启动和本地下载。缺少测试包时通过 `gh` 下载至 `target/`。
- 运行 `./scripts/test-local-download`，在临时用户目录和独立端口通过 NSH 界面从 GitHub 安装正式版引擎，验证微信缓存授权引导、无代理下载、视频发现与选择下载、内置和 Go 任务隔离、清理记录后保留文件、停止 Go 后使用内置队列及正常退出。需 GitHub 网络连接，默认使用 PATH 中的 `nsh`，可通过 `NSH_BIN` 指定路径。
