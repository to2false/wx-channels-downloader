## 项目脚本

- 在 Apple Silicon Mac 上运行 `./scripts/package-macos`，构建内置下载和代理服务的 Rust 客户端，在 `target/dist/` 生成本机签名的 `视频号下载器.app` 和 ZIP 分发包。
- 运行 `./scripts/test-engine`，验证 Rust 下载队列、明文 HTTP 视频识别、视频记录接收、列表合并、回环代理转发、HTTPS 代理证书隔离、证书文件替换检测和异常退出恢复。无需安装外部下载引擎。
- 运行 `./scripts/test-local-download`，通过 NSH 在临时用户目录验证本机视频记录上报、视频选择与下载、直链下载、记录清理和正常退出。使用 Python 3 提供回环数据和本机测试文件，无需微信缓存，不接管系统代理。默认使用 PATH 中的 `nsh`，可通过 `NSH_BIN` 指定路径。
