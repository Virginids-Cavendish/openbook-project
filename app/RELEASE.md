# Rust 阅读器安装包

主仓 `main` 更新程序后，GitHub Actions 的 **Build OpenBook Reader (Rust)** 会运行 Rust 测试、阅读器 JS 测试，并实际启动打包后的示例书做 HTTP 检查。通过后，可以在该运行的 **Artifacts** 下载适合自己的安装包（需登录 GitHub）。正式版本标签 `v<版本号>` 必须与 Cargo 版本完全一致，并在全部平台通过检查后才会产生 [Release](https://github.com/Jangtsorngnan/openbook-project/releases)。

| 平台 | 安装包 |
| --- | --- |
| Windows 64 位 | `openbook-<版本>-windows-x64.zip` |
| Linux x86_64 | `openbook-<版本>-linux-x64.tar.gz` |
| Linux aarch64 | `openbook-<版本>-linux-arm64.tar.gz` |

每个包附 SHA-256 校验文件。Actions 工件本身通常也是 ZIP，先解开外层，再解开这里列出的安装包。

**Windows：** 解压到独立目录，双击「启动.bat」。`app/openbook-server.exe` 与 `app/web/`、`app/demo/` 随包提供；不用安装开发环境。更新时先停止服务并备份 `app/data/`，再将新安装包的文件覆盖到旧程序目录，保留原始 data；也可以新旧目录分开并显式指定已备份的数据目录。

**Linux：** 解开 tar.gz 后，在解压目录运行：

```sh
./app/openbook-server serve --host 127.0.0.1 --port 8787
```

安装包按 Ubuntu 22.04 的 glibc 环境构建；ARM64 不代表所有 ARM 设备，Android/Termux 的 Bionic、32 位 ARM 和更旧的 glibc 未在此构建矩阵中验证。若不兼容，需按实际设备 ABI 从源码构建。局域网或容器部署仍按 [部署说明](README.md) 配置。

**源码构建：** 可在安装 Rust stable 后，在仓库根目录运行：

```sh
cargo build --manifest-path app/Cargo.toml --locked --release --no-default-features
```

可执行文件位于 `app/target/release/`；Windows 根目录「启动.bat」可识别已编译的程序。默认构建不包含模型、账户、书稿缓存或本机 data；解压即可运行服务。预览版不等于真机或线上部署已通过。
