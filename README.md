<p align="center"><img src="app/web/icon.svg" width="88" height="88" alt=""></p>

<h1 align="center">OpenBook Project</h1>
<p align="center">打开一本书，读译文，随时对照原文。不满意这一句？我们一起来改。</p>
<p align="center">
  <a href="https://github.com/Jangtsorngnan/openbook-project/archive/refs/heads/main.zip"><strong>下载源码</strong></a>
  · <a href="https://github.com/Jangtsorngnan/openbook-library">书库</a>
  · <a href="Skill/SKILL.md">Skill</a>
  · <a href="TODO.md">进度</a>
</p>

## 界面预览

<p align="center"><img src="docs/screenshots/bookshelf.png" width="840" alt="开放书库书架，展示四本书的封面、书名与版次"></p>

<details>
<summary>展开工作台预览</summary>

<p align="center"><img src="docs/screenshots/workbench.png" width="1080" alt="校订工作台，左侧是目录，中间是当前译文，右侧是原文参照"></p>

<sub>PS：呆龙友情路过，暂无参展计划。</sub>

</details>

## 开始阅读

Windows 从 [Actions](https://github.com/Jangtsorngnan/openbook-project/actions) 下载已通过构建的 Windows 程序包，解压后双击「启动.bat」。源码使用 Rust stable 构建。自带一本示例书。

想读更多？把 [书库](https://github.com/Jangtsorngnan/openbook-library) 解压到程序旁边，文件夹命名为 <code>openbook-library</code>，重新启动。

| 纯读 | 对照 | 工作台 |
| --- | --- | --- |
| 只看一种语言 | 左右读原文与译文 | 边看参照，边改译文 |

## 一起完善

改一句，注明书名、版本和段号。译一本，把 [Skill](Skill/SKILL.md) 交给自己的 Agent。新译本保留原段号，方便大家切换比较。

[贡献指南](CONTRIBUTING.md) · [部署与管理](app/README.md) · [数据标准](Skill/数据标准.md) · [开发约定](AGENTS.md)

本机版本：运行 `app\run.cmd --version`（Linux 用 `app/target/release/openbook-server --version`）。安装包与源码构建见 [安装说明](app/RELEASE.md)。版本带 `-dev` 表示还在开发验证。

程序代码和自行编写的配套技术文档采用 [MIT License](LICENSE)。第三方依赖、素材及书稿不因本协议改变原有授权。

---

<p align="center">
  <a href="https://github.com/Jangtsorngnan"><img src="docs/owner-profile.svg" width="136" alt="Jangtsorngnan"></a>
  <img src="docs/along-profile.svg" width="136" alt="ChatGPT 阿龙">
  <a href="https://github.com/Virginids-Cavendish"><img src="docs/contributor-profile.svg" width="136" alt="Virginids-Cavendish"></a>
</p>
