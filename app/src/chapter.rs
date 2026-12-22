use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

pub const TRANSLATABLE_KINDS: &[&str] = &[
    "heading",
    "paragraph",
    "quote",
    "list",
    "table",
    "caption",
    "note",
];
pub const EXEMPT_KINDS: &[&str] = &["figure", "gap"];

fn footnote_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[\^([^\]]*)\]").expect("valid footnote regex"))
}

pub fn extract_footnotes(text: &str) -> Vec<String> {
    footnote_regex()
        .captures_iter(text)
        .map(|cap| cap[1].to_string())
        .collect()
}

pub fn is_translatable_kind(kind: &str) -> bool {
    TRANSLATABLE_KINDS.contains(&kind)
}

pub fn is_allowed_kind(kind: &str) -> bool {
    TRANSLATABLE_KINDS.contains(&kind) || EXEMPT_KINDS.contains(&kind)
}

pub fn blocks_of<'a>(source: &'a Value, errors: &mut Vec<String>) -> Option<&'a Vec<Value>> {
    if let Some(arr) = source.as_array() {
        return Some(arr);
    }
    if let Some(obj) = source.as_object() {
        match obj.get("blocks") {
            None => {
                errors.push("原文：缺少 blocks 数组".to_string());
                return None;
            }
            Some(v) => {
                if let Some(arr) = v.as_array() {
                    return Some(arr);
                }
                errors.push("原文：blocks 必须是数组".to_string());
                return None;
            }
        }
    }
    errors.push("原文：应为块数组或含 blocks 数组的对象".to_string());
    None
}

/// Validates chapter structure and translation segment/footnote consistency.
/// Returns `(errors, footnote_warnings)`. When `collect_footnote_warnings` is false,
/// footnote mismatches are added to `errors` instead of `footnote_warnings`.
pub fn validate_chapter(
    source: &Value,
    translation: &Value,
    collect_footnote_warnings: bool,
) -> (Vec<String>, Vec<String>) {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    let Some(blocks) = blocks_of(source, &mut errors) else {
        return (errors, warnings);
    };

    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut originals: HashMap<String, Vec<String>> = HashMap::new();

    for (i, block) in blocks.iter().enumerate() {
        let Some(obj) = block.as_object() else {
            errors.push(format!("第 {} 块：块必须是对象", i + 1));
            continue;
        };

        let block_id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let valid_id = !block_id.is_empty();
        let label = if valid_id {
            format!("段 {}（第 {} 块）", block_id, i + 1)
        } else {
            format!("第 {} 块", i + 1)
        };

        if !valid_id {
            errors.push(format!("{}：id 必须是非空字符串", label));
        } else if let Some(&first_idx) = seen.get(block_id) {
            errors.push(format!(
                "{}：段号重复，首次出现于第 {} 块",
                label,
                first_idx + 1
            ));
        } else {
            seen.insert(block_id.to_string(), i);
            let txt = obj.get("text").and_then(|v| v.as_str()).unwrap_or("");
            originals.insert(block_id.to_string(), extract_footnotes(txt));
        }

        let kind = obj.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        if kind.is_empty() {
            errors.push(format!("{}：kind 必须是非空字符串", label));
        } else if !is_allowed_kind(kind) {
            errors.push(format!("{}：未知类型 '{}'", label, kind));
        } else if is_translatable_kind(kind) {
            let txt = obj.get("text").and_then(|v| v.as_str());
            if txt.map(|s| s.is_empty()).unwrap_or(true) {
                errors.push(format!("{}：{} 缺少非空字符串 text", label, kind));
            }
        }
    }

    let Some(tr_map) = translation.as_object() else {
        errors.push("译文：应为段号到字符串的映射".to_string());
        return (errors, warnings);
    };

    for (seg, value) in tr_map {
        if !seen.contains_key(seg) {
            errors.push(format!("段 {}：译文中出现未知段号", seg));
            continue;
        }
        let Some(val_str) = value.as_str() else {
            errors.push(format!("段 {}：译文必须是字符串", seg));
            continue;
        };
        if val_str.is_empty() {
            continue;
        }
        let expected = originals.get(seg).map(|v| v.as_slice()).unwrap_or(&[]);
        let actual = extract_footnotes(val_str);
        if expected.len() != actual.len() {
            let msg = format!(
                "段 {}：注码数量不一致（原文 {} 个，译文 {} 个）",
                seg,
                expected.len(),
                actual.len()
            );
            if collect_footnote_warnings {
                warnings.push(msg);
            } else {
                errors.push(msg);
            }
        } else if expected != actual.as_slice() {
            let msg = format!(
                "段 {}：注码顺序或内容不一致（原文 {:?}，译文 {:?}）",
                seg, expected, actual
            );
            if collect_footnote_warnings {
                warnings.push(msg);
            } else {
                errors.push(msg);
            }
        }
    }

    (errors, warnings)
}

pub fn validate_single_edit(row: &BlockRow, new_text: &str) -> Result<(), String> {
    let mut row_map = Map::new();
    row_map.insert("id".to_string(), Value::String(row.id.clone()));
    row_map.insert("kind".to_string(), Value::String(row.kind.clone()));
    if let Some(t) = &row.text {
        row_map.insert("text".to_string(), Value::String(t.clone()));
    }
    let src = Value::Array(vec![Value::Object(row_map)]);
    let mut tr = Map::new();
    tr.insert(row.id.clone(), Value::String(new_text.to_string()));
    let (errors, _) = validate_chapter(&src, &Value::Object(tr), false);
    if let Some(first) = errors.into_iter().next() {
        Err(first)
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockRow {
    pub id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChapterBlockResponse {
    pub id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    pub translated: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub versions: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EditPayload {
    pub id: String,
    pub previous: String,
    pub text: String,
}

#[derive(Debug)]
pub struct ContributionError {
    pub message: String,
    pub stale: bool,
}

fn json_escape_ascii(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c if c.is_ascii() => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{:04x}", unit));
                }
            }
        }
    }
    out.push('"');
}

/// Canonical SHA-256 revision hash over sorted, compact ASCII JSON.
pub fn chapter_revision(translated: &BTreeMap<String, String>) -> String {
    let mut wire = String::with_capacity(translated.len() * 32 + 2);
    wire.push('{');
    for (idx, (k, v)) in translated.iter().enumerate() {
        if idx > 0 {
            wire.push(',');
        }
        json_escape_ascii(k, &mut wire);
        wire.push(':');
        json_escape_ascii(v, &mut wire);
    }
    wire.push('}');
    let digest = Sha256::digest(wire.as_bytes());
    hex::encode(digest)
}

pub fn plan_contribution(
    rows: &[BlockRow],
    translated: &BTreeMap<String, String>,
    selected: &[EditPayload],
) -> Result<BTreeMap<String, String>, ContributionError> {
    let block_map: HashMap<&str, &BlockRow> = rows.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut updated = translated.clone();
    let mut seen: HashSet<&str> = HashSet::new();

    for item in selected {
        if item.text.chars().count() > 100_000 {
            return Err(ContributionError {
                message: format!("段落过长：{}", item.id),
                stale: false,
            });
        }
        let Some(&row) = block_map.get(item.id.as_str()) else {
            return Err(ContributionError {
                message: format!("选中条目重复或不可修改：{}", item.id),
                stale: false,
            });
        };
        if !seen.insert(item.id.as_str()) || row.kind == "figure" || row.kind == "gap" {
            return Err(ContributionError {
                message: format!("选中条目重复或不可修改：{}", item.id),
                stale: false,
            });
        }
        let current = translated.get(&item.id).map(|s| s.as_str()).unwrap_or("");
        if current != item.previous {
            return Err(ContributionError {
                message: format!("站内译文已变化，请重新核对：{}", item.id),
                stale: true,
            });
        }
        if let Err(err) = validate_single_edit(row, &item.text) {
            return Err(ContributionError {
                message: err,
                stale: false,
            });
        }
        if item.text != current {
            updated.insert(item.id.clone(), item.text.clone());
        }
    }

    if updated == *translated {
        return Err(ContributionError {
            message: "没有实际改动".to_string(),
            stale: false,
        });
    }
    Ok(updated)
}


#[cfg(test)]
mod parity_tests {
    use super::*;

    #[test]
    fn revision_matches_canonical_ascii_json_golden() {
        let m = BTreeMap::from([
            ("😀".into(), "\u{7f}\u{1f}\u{80}\n雪😀".into()),
            ("a".into(), "a\t/b\"\\".into()),
            ("中文".into(), "汉字".into()),
        ]);
        // Canonical JSON: ASCII escapes, sorted keys, compact separators.
        assert_eq!(chapter_revision(&m), "5fbb711cd7dceb767b5ea86dad50fc805294a9a2e5627ad6fdf2d2d383246ca1");
    }

    fn paragraph(id: &str, text: &str) -> BlockRow {
        BlockRow { id: id.into(), kind: "paragraph".into(), text: Some(text.into()), level: None, image: None }
    }

    fn edit(id: &str, previous: &str, text: &str) -> EditPayload {
        EditPayload { id: id.into(), previous: previous.into(), text: text.into() }
    }

    #[test]
    fn contribution_selection_has_no_partial_effect_on_stale_or_invalid_notes() {
        let rows = vec![paragraph("A", "Original"), paragraph("B", "Original[^1]")];
        let before = BTreeMap::from([("A".into(), "旧".into()), ("B".into(), "旧[^1]".into())]);
        let first = edit("A", "旧", "新");
        let stale = plan_contribution(&rows, &before, &[first.clone(), edit("B", "另一版本", "新[^1]")]).unwrap_err();
        assert!(stale.stale);
        let invalid = plan_contribution(&rows, &before, &[first.clone(), edit("B", "旧[^1]", "新")]).unwrap_err();
        assert!(!invalid.stale);
        assert_eq!(before["A"], "旧");
        assert_eq!(before["B"], "旧[^1]");
        let result = plan_contribution(&rows, &before, &[first]).unwrap();
        assert_eq!(result["A"], "新");
        assert_eq!(result["B"], before["B"]);
    }

    #[test]
    fn contribution_length_limit_counts_unicode_codepoints() {
        let rows = [paragraph("A", "Original")];
        let before = BTreeMap::new();
        assert!(plan_contribution(&rows, &before, &[edit("A", "", &"中".repeat(100_000))]).is_ok());
        assert!(plan_contribution(&rows, &before, &[edit("A", "", &"中".repeat(100_001))]).is_err());
    }
}
