"""书、章节、版次约定。写新书只用 数据/原文 和 数据/版本。"""
import re
from pathlib import Path

SKILL = Path(__file__).resolve().parents[1]
ROOT = SKILL.parent if SKILL.parent.name != "skills" or SKILL.parent.parent.name != ".agents" else SKILL.parents[2]


if (ROOT / "app/Cargo.toml").is_file():
    ROOT = next((p for p in (ROOT.parent/"openbook-library", ROOT.parent/"书库") if p.is_dir()), ROOT.parent/"openbook-library")


def backup_root(root):
    folder = root.parent / "备份" / "书库迁移"
    if not folder.resolve().is_relative_to(root.parent.resolve()):
        raise ValueError("备份目录指向其他位置")
    return folder

CFG = "数据/项目.json"
RECORD = "数据/参考/迁移记录.json"
RESERVED = {"原文","资源","源文件","参考","工作","交付","清洗","对照","脚本","备份","术语库","索引"}


def valid_version(name):
    return (isinstance(name,str) and name not in RESERVED and not name.startswith(("_","."))
            and bool(re.fullmatch(r"[\w一-龥][- .\w一-龥]*",name)) and name[-1] not in ". ")


def source_dir(book):
    if (book/"数据/原文").is_dir():
        return book/"数据/原文"
    main = book/"原文/清洗/章节"
    old = book/"原文/章节"
    return old if not any(main.glob("*.json")) and any(old.glob("*.json")) else main


def version_dir(book, version):
    if not valid_version(version):
        raise ValueError(f"无效或保留的版本名 {version!r}")
    folder = book/"数据"/version if (book/"数据/原文").is_dir() else book/"译文"/version/"章节"
    if not folder.resolve().is_relative_to(book.resolve()):
        raise ValueError("版本目录越界")
    return folder


def versions(book):
    modern = (book/"数据/原文").is_dir()
    folder = book/("数据" if modern else "译文")
    for v in sorted(folder.glob("*")):
        if v.is_dir() and valid_version(v.name):
            d = version_dir(book,v.name)
            if any(d.glob("*.json")):
                yield v.name,d
