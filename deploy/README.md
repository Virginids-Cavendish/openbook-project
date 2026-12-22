# Linux 与容器部署

程序和书库分开；默认构建不启用模型功能、不下载模型。不要让旧版程序或多个服务同时使用同一数据目录。升级前停旧进程并备份完整数据，不迁移或清空书稿、账号和编辑记录。

## Linux 独立站点

在项目根目录安装 Rust stable 后执行：

~~~sh
cargo build --manifest-path app/Cargo.toml --locked --release --no-default-features
cd app
./target/release/openbook-server password
./target/release/openbook-server serve --site-only
~~~

默认数据目录仍为 `app/data`，监听 `127.0.0.1:8787`。另一个数据目录可用 `OBL_DATA` 指定；切换版本时保持原路径。外网使用同源 HTTPS 反向代理，不直接开放公网端口。

## Docker Compose

在 `app/` 目录运行。原先 Compose 的 `library` 服务、命名卷和容器目录 `/opt/obl/data` 均保留，容器仍由非 root 用户运行；不要更换 Compose 项目名，否则默认卷名会改变。已有数据卷先停服务并备份，再重建：

~~~sh
docker compose stop library
docker compose build library
docker compose run --rm library password
docker compose up -d library
~~~

已有管理员密码时，跳过 `password`。导入书稿默认只作预检，确认后加 `--apply`。例如停服务后，把已有书稿目录只读挂载进行导入：

~~~sh
docker compose stop library
docker compose run --rm -v "/path/to/book:/tmp/book:ro" library import --path /tmp/book --edition V1
docker compose run --rm -v "/path/to/book:/tmp/book:ro" library import --path /tmp/book --edition V1 --apply
docker compose up -d library
~~~

不要用 `docker compose down -v`，也不要给同一数据卷启动多个副本。默认宿主机仅回环地址可访问；容器内部监听全部接口是容器端口转发所需。

## Linux 用户级服务（公开直读书库）

主仓与书库路径沿用 `~/openbook-project`、`~/openbook-library`。后者仅可放获准公开的书稿；模板以 `OBL_BOOKS_DIR` 只读模式启动，不加载私人本机工作稿。若此前安装了旧服务，先停旧进程。构建完成后：

~~~sh
systemctl --user stop openbook.service
mkdir -p ~/.config/systemd/user
cp deploy/openbook.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now openbook.service
~~~

模板默认回环监听。需要让局域网用户访问时，用 `systemctl --user edit openbook.service` 创建本地覆盖，将 `OPENBOOK_HOST` 设置为设备实际局域网 IP（不要提交个人网络配置）：

~~~ini
[Service]
Environment=OPENBOOK_HOST=192.168.x.x
~~~

保存后重新加载并重启服务。验证首页、书架、第一章及访客权限；外部代理仍需 HTTPS。直读书库和站内可编辑副本是独立模式。

## 低功耗 ARM 设备

在设备上确认 `uname -m`、`getconf LONG_BIT` 和 libc。64 位 ARM GNU/Linux 通常使用 `aarch64-unknown-linux-gnu`；32 位 Linux ARM 则需按实际 ABI 选择对应目标。Android/Termux 与普通 GNU/Linux 的 ABI 不同，不能混用二进制。可优先在同架构机器本地构建；例如 64 位 ARM GNU/Linux 交叉编译时（需先安装匹配 sysroot 和链接器）：

~~~sh
rustup target add aarch64-unknown-linux-gnu
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc cargo build --manifest-path app/Cargo.toml --locked --release --no-default-features --target aarch64-unknown-linux-gnu
~~~

生成文件位于 `app/target/aarch64-unknown-linux-gnu/release/openbook-server`。核验目标机器 glibc 兼容性后放入服务模板使用的目录，并保留同版 `app/web` 与 `app/demo`。未在目标设备实测前，不承诺 ARM 性能或兼容性。

如需通过多阶段 Docker 镜像构建 ARM64 版本，或采用「电脑离线预建向量分片（`index-vectors`）+ 低配设备只读查询（`--query-only-vector` / `OBL_LOCAL_MODEL=bge-small-zh`）」，请参考 [app/DEPLOY_LOWSPEC.md](../app/DEPLOY_LOWSPEC.md) 与 [app/Dockerfile.arm64](../app/Dockerfile.arm64)。

## 验收

停服务后完整备份并试恢复数据；验证示例/站内书架、游客与管理员权限、章节、离线功能及旧账号；同一数据目录只允许单写入进程。部署失败时保留新写入，不用旧备份覆盖。
