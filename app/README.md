# OpenBook Project · 开放书库

把标准章节 JSON 放到独立站点。游客免登录阅读上架书籍，手机默认纯读，电脑默认对照，管理员用一个密码管理上下架、按段修改译文。程序自带原创短文《山谷来信》。本机导入的书、密码和编辑记录保存在 data 目录，不随发布包传播。

## Windows 快速使用

按 [安装说明](RELEASE.md) 下载 Windows 程序包，解压后双击「启动.bat」。若从源码拉取，安装 Rust stable 后启动器会增量构建发布版。打开 http://127.0.0.1:8787/ 即可阅读。

若旁边有「书库」工作区，本机启动后默认显示「本机」。书名下切换版本，进入工作台后也能在设置里选底本。原文和译文从项目目录读取，个人修改留在当前浏览器。进入「站内」可看已导入的副本。选择对外监听地址时不会自动加载本机书稿。

1. 双击「设置管理员.bat」，两次输入同一密码，至少 12 个字符。输入时屏幕不回显。重设后旧登录失效。
2. 在书架点「管理员登录」。无需注册。未设密码时只能保留个人改稿，无法更新站内译本。
3. 双击「导入书籍.bat」，给出书目录、译本、正标题和作者。导入的副本默认下架。上架后所有能访问站点的人都可以读取该书原文、所选译本及相关图片。
4. 「工作台」可直接改现译。「段」复制双语整段，「选」复制选文。点「复制」可附上原文或译文。「现、原、底」切换本段，最右边是只读参照区。个人改稿保存在当前浏览器。「···」可[导出文字与替换图](CONTRIBUTIONS.md)，管理员确认「更新站内译文」后写入站内副本。
5. 点现译中的插图，右边展开原图。粘贴图片或拖入图片文件替换，右键点替换图恢复原图。替换仅保存在当前浏览器的个人稿里。书库备份请保留整个 data 目录。

## 从仓库部署

在主程序根目录构建：

~~~sh
cargo build --manifest-path app/Cargo.toml --locked --release --no-default-features
cd app
./target/release/openbook-server password
./target/release/openbook-server serve --site-only
~~~

已有管理员密码时不需要重设。Docker Compose、Linux systemd 与低功耗 ARM 设备见 [部署说明](../deploy/README.md)。`--site-only` 和容器模式不加载旁边的本机工作稿，也不与 `OBL_BOOKS_DIR` 直读混用。默认监听回环地址；部署外网时用同源 HTTPS 反向代理。相同数据目录只运行一个服务进程。会话有效期 12 小时，重启后需重新登录。

先用原创示例验收：匿名浏览能读已上架章节，不能打开未上架章节、封面和插图的直连地址，也不能修改站内译文。管理员在书架确认所选书及版次后才上架。公开前确认有权发布所选原文、译文和图片。

备份前停服务，完整备份 `data`（容器中为 `/opt/obl/data`，不要用 `docker compose down -v` 删除数据卷）。恢复到新数据目录或新卷，先核对书架、章节和最近改稿，再接回 HTTPS 入口。GitHub Pages 可另做只读演示，不能运行管理员编辑服务。

## 批量导入与上架

清单用 UTF-8 JSON。每行一个书目和版次；`book_id` 是书目固定编号，目录可更名或搬迁，不用随之改编号。路径相对于清单文件，可选填预期章节；如果原文和译文都少了同一章，预期章节清单可以查出。也可填写 `title`、`author` 和 `start` 覆盖书稿默认值。

~~~json
[
  {"book_id":"example","path":"./demo","edition":"V1","chapters":["C001"]}
]
~~~

~~~sh
./target/release/openbook-server batch --manifest books.json
./target/release/openbook-server batch --manifest books.json --apply
~~~

第一条只预检并输出结果，不写入站内书库。第二条把通过的书导入为未上架副本；仍需管理员逐本选定书和版次上架。单本失败不阻断其他书，退出码为 2 表示批内有失败；把失败项单独留在清单里即可重试。同一书目与版次、相同内容重复导入会跳过；内容变了则保留站内原有记录，另建版次再导入。清单和报告可能含未发布书稿信息，只供本地使用。


## 书架搜索与标签

在「搜书」里输入书名、作者、主题或来源，多个词用空格分隔。书架会匹配常用近义词。站内启用向量索引后，还会补充语义搜索结果。公开主题和来源分别取自 `数据/项目.json` 的 `public_tags` 和 `public_source`。

想建自己的版本，可 fork [开放书库书稿仓库](https://github.com/Jangtsorngnan/openbook-library)，按统一格式维护有权分享的书稿；发回上游仍需提交变更并经维护者审核。站内不会替你 fork 或发布 GitHub 内容。

## 离线阅读

在 HTTPS 站内书架，点已上架书籍旁的「保存离线」。同一浏览器断网时仍可打开已保存的书，回到上次的位置。重新联网并打开该书时会检查更新，未完整下载的新版本不会替换旧版。离线时不能修改站内译文，不保存未上架书籍或管理员资料；清空浏览器站点数据也会清除离线副本。

## 本地部署与局域网访问

主程序与书库分开存放。Linux ARM、局域网监听、Docker 数据卷升级与恢复见 [部署说明](../deploy/README.md)。不要移动或删除 `app/data`。

书稿变更用 Git 管理，浏览器里的个人修改仍需导出。[书籍格式](FORMAT.md) · [Skill](../Skill/SKILL.md)

## 开发验证

在仓库根目录检查 Rust 和共享读者界面（测试脚本是开发工具，安装包不需要它们）：

~~~sh
cargo test --manifest-path app/Cargo.toml --locked --no-default-features
cargo build --manifest-path app/Cargo.toml --locked --release --no-default-features
python app/tests/startup.py --rust-bin app/target/release/openbook-server
python app/tests/contract.py --rust-bin app/target/release/openbook-server --direct --auth-offline
python app/tests/transaction_parity.py --rust-bin app/target/release/openbook-server
node --test app/tests/*.test.cjs
~~~

安装 Playwright 与 Chromium 后可运行 `app/tests/browser_parity.py` 和 `app/tests/offline-browser.py`，测试合成数据，不使用真实书稿。性能验证见 `tools/benchmark_reader.py`。
