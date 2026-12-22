"""Export cleaned source and check paragraph alignment for a text-first book."""

import argparse
import json
import os
import re
from pathlib import Path
from tempfile import NamedTemporaryFile
from urllib.parse import quote
from book_layout import source_dir, version_dir


NOTE_REF = re.compile(r"\[\^([^\]\r\n]+)\]")
TRANSLATABLE = {"heading", "paragraph", "quote", "list", "table", "caption", "note"}
BLOCK_KINDS = TRANSLATABLE | {"figure", "gap"}


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"重复字段或编号 {key}")
        result[key] = value
    return result


def read_json(path):
    try:
        return json.loads(path.read_text(encoding="utf-8-sig"), object_pairs_hook=unique_object)
    except (OSError, ValueError) as exc:
        raise ValueError(f"{path}：{exc}") from exc


def asset_for(project, block):
    asset = block.get("asset")
    if not isinstance(asset, str) or not asset or Path(asset).anchor:
        raise ValueError(f"{block['id']} 的图片应使用相对本书项目的路径")
    path = (project / asset).resolve()
    if not path.is_relative_to(project.resolve() / "数据" / "资源") or not path.is_file():
        raise ValueError(f"{block['id']} 的图片应位于 数据/资源/ 且文件存在：{asset}")
    return path


def chapter_order(path):
    stem = path.stem.casefold()
    if stem in {"preface", "foreword", "introduction", "front_matter", "前言", "序"}:
        group = 0
    elif stem in {"appendix", "bibliography", "index", "附录", "索引", "参考文献"}:
        group = 2
    else:
        group = 1
    parts = tuple(int(part) if index % 2 else part for index, part in enumerate(re.split(r"([0-9]+)", stem)))
    return group, parts, path.name


def read_chapters(project, chapter_dir, notices):
    files = sorted((path for path in chapter_dir.glob("*.json") if path.is_file()), key=chapter_order)
    if not files:
        raise ValueError(f"没有已清洗的章节：{chapter_dir}")

    chapters = {}
    orders = {}
    notes = set()
    refs = {}
    seen = set()
    for path in files:
        chapter = path.stem
        try:
            record = read_json(path)
        except ValueError as exc:
            notices.append(str(exc))
            continue
        if isinstance(record, dict) and isinstance(record.get("order"), int):
            orders[chapter] = record["order"]
        blocks = record.get("blocks") if isinstance(record, dict) else record
        if not isinstance(blocks, list):
            notices.append(f"{path.name} 无法读取原文块")
            continue
        chapters[chapter] = []
        for index, block in enumerate(blocks, 1):
            label = f"{path.name} 第 {index} 块"
            if not isinstance(block, dict):
                notices.append(f"{label} 无法读取")
                continue
            block_id = block.get("id")
            if not isinstance(block_id, str) or not block_id.strip() or block_id in seen:
                notices.append(f"{label} 的编号无效或重复：{block_id!r}")
                continue
            seen.add(block_id)
            kind = block.get("kind", "paragraph")
            if not isinstance(kind, str) or kind not in BLOCK_KINDS:
                notices.append(f"{block_id} 的块类型无法识别，按普通段落读取")
                kind = "paragraph"
            location = block.get("location") or block_id
            body = block.get("text", "")
            if not body and isinstance(block.get("texts"), dict):
                body = block["texts"].get("es", "")
            if not isinstance(body, str) or (kind in TRANSLATABLE and not body.strip()):
                notices.append(f"{block_id} 缺少原文文本")
                body = ""
            level = block.get("level", 1)
            if kind == "heading":
                if type(level) is not int or not 1 <= level <= 6:
                    notices.append(f"{block_id} 的标题按一级显示")
                    level = 1
            if kind == "figure":
                try:
                    asset_for(project, block)
                except (OSError, ValueError, RuntimeError) as exc:
                    notices.append(str(exc))
            if kind == "note":
                notes.add(block_id)
            if kind in TRANSLATABLE:
                refs[block_id] = set(NOTE_REF.findall(body))
            chapters[chapter].append(dict(block, kind=kind, text=body, level=level, location=location))

    for block_id, targets in refs.items():
        if targets - notes:
            missing = ", ".join(sorted(targets - notes))
            notices.append(f"{block_id} 的注码找不到对应原注：{missing}")
    if not chapters:
        raise ValueError(f"没有可读取的章节：{chapter_dir}")
    if orders and orders.keys() == chapters.keys() and len(set(orders.values())) == len(chapters):
        chapters = dict(sorted(chapters.items(), key=lambda item: orders[item[0]]))
    elif orders:
        notices.append("部分章节缺少明确顺序或顺序重复，按文件名排列")
    return chapters


def render_source(project, chapters, output):
    paragraphs = []
    for blocks in chapters.values():
        for block in blocks:
            body = block.get("text", "")
            if not body and isinstance(block.get("texts"), dict):
                body = block["texts"].get("es", "").strip()
            kind = block["kind"]
            if not body and kind in TRANSLATABLE:
                body = f"【缺少原文 · {block['id']}】"
            if kind == "heading":
                body = f"{'#' * block['level']} {body}"
            elif kind == "quote":
                body = "\n".join(f"> {line}" for line in body.splitlines())
            elif kind == "note":
                note_body = body.replace("\n", "\n    ")
                body = f"[^{block['id']}]: {note_body}"
            elif kind == "figure":
                try:
                    asset = asset_for(project, block)
                    url = quote(Path(os.path.relpath(asset, output.parent)).as_posix())
                    alt = body.replace("[", r"\[").replace("]", r"\]")
                    body = f"![{alt}]({url})"
                except (OSError, ValueError, RuntimeError):
                    body = f"【图片无法读取 · {block['id']}】"
            elif kind == "gap":
                body = f"【原文无法可靠识别 · {block['location']}】"
            paragraphs.append(body)
    return "\n\n".join(paragraphs) + "\n"


def write_source(path, body):
    with NamedTemporaryFile(
        mode="w", encoding="utf-8", newline="\n", dir=path.parent, delete=False
    ) as temporary:
        temp_path = Path(temporary.name)
        try:
            temporary.write(body)
            temporary.close()
            temp_path.replace(path)
        finally:
            temp_path.unlink(missing_ok=True)


def check_translation(path, blocks):
    translation = read_json(path)
    if not isinstance(translation, dict):
        raise ValueError(f"{path} 应为块编号到译文的对象")
    expected = {block["id"]: block["text"] for block in blocks if block["kind"] in TRANSLATABLE}
    missing = expected.keys() - translation.keys()
    extra = translation.keys() - {b["id"] for b in blocks}
    if missing or extra:
        raise ValueError(f"{path} 编号不对应，缺少 {sorted(missing)}，多出 {sorted(extra)}")

    notes = {b["id"]:b.get("translation_notes") for b in blocks}
    for block_id, original in expected.items():
        text = translation[block_id]
        if not isinstance(text, str) or not text.strip():
            raise ValueError(f"{path} 的 {block_id} 译文为空或格式有误")
        if "\n" in text or "\r" in text or text != text.strip():
            raise ValueError(f"{path} 的 {block_id} 含换行或首尾空白")
        if (notes[block_id] or NOTE_REF.findall(original)) != NOTE_REF.findall(text):
            raise ValueError(f"{path} 的 {block_id} 注码与原文不对应")


def main():
    parser = argparse.ArgumentParser(description="生成文字书清洗原文并检查译文编号")
    subcommands = parser.add_subparsers(dest="command", required=True)
    source = subcommands.add_parser("source", help="从已清洗章节生成可读原文")
    source.add_argument("project", type=Path, help="具体的书项目目录")
    check = subcommands.add_parser("check", help="检查清洗原文与指定译文版本")
    check.add_argument("project", type=Path, help="具体的书项目目录")
    check.add_argument("--version", required=True)
    check.add_argument("--check-source", action="store_true", help="另查自动生成的清洗原文.md 是否同步")
    check.add_argument("--chapter", action="append", help="仅检查指定章，可重复提供")

    args = parser.parse_args()
    try:
        project = args.project.resolve()
        clean_dir = (project / ("清洗" if (project/"数据").is_dir() else "原文/清洗")).resolve()
        if not clean_dir.is_relative_to(project):
            raise ValueError("清洗目录须位于本书项目内")
        notices = []
        src = source_dir(project)
        chapters = read_chapters(project, src, notices)
        output = clean_dir / "清洗原文.md"
        body = render_source(project, chapters, output)
        if args.command == "source":
            clean_dir.mkdir(exist_ok=True)
            if notices:
                raise ValueError("\n".join(notices))
            write_source(output, body)
            print(f"清洗原文已生成（{len(chapters)} 个章节文件）：{output}")
            for notice in notices:
                print(notice)
            return

        if not args.version or args.version.startswith((".", "_")) or Path(args.version).name != args.version:
            raise ValueError("版本必须为单个可见目录名")
        if args.check_source and (not output.is_file() or output.read_text(encoding="utf-8-sig") != body):
            raise ValueError(f"请先从当前章节数据生成清洗原文：{output}")
        selected = list(dict.fromkeys(args.chapter)) if args.chapter else chapters
        for chapter in selected:
            if chapter not in chapters:
                raise ValueError(f"清洗原文缺少章节：{chapter}")
        draft_dir = version_dir(project, args.version)
        if not args.chapter:
            notices.extend(f"多余章节：{p.name}" for p in draft_dir.glob("*.json") if p.stem not in chapters)
        for chapter in selected:
            try:
                check_translation(draft_dir / f"{chapter}.json", chapters[chapter])
            except (OSError, ValueError) as exc:
                notices.append(str(exc))
        if notices:
            parser.exit(1, "\n".join(notices) + "\n")
        print(f"{args.version} 结构检查通过（{len(selected)} 个章节文件）")
    except (OSError, ValueError) as exc:
        parser.exit(1, f"检查未通过：{exc}\n")


if __name__ == "__main__":
    main()
