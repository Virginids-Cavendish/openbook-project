use crate::store::{
    ApiError, BookSummary, canonical_inside, chapter_paths, chapter_title, edition_text,
    load_json, load_json_typed, load_site_book_stored, raw_blocks,
};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const PRESET_TAGS: [&str; 10] = [
    "历史",
    "哲学",
    "文学",
    "人类学",
    "社会学",
    "数学",
    "密码学",
    "人工智能",
    "金融学",
    "经济学",
];

pub const EXACT_MAX_HITS_PER_BOOK: usize = 3;
pub const EXACT_DEFAULT_LIMIT: usize = 30;
pub const EXACT_MAX_LIMIT: usize = 50;

/// Filters and deduplicates tags, preserving canonical `PRESET_TAGS` order.
pub fn normalize_tags(raw: &[String]) -> Vec<String> {
    let set: HashSet<&str> = raw.iter().map(|s| s.trim()).collect();
    PRESET_TAGS
        .iter()
        .filter(|tag| set.contains(**tag))
        .map(|tag| (*tag).to_string())
        .collect()
}

// =========================================================================
// Exact Search Engine (Title / Author / ISBN / Content)
// =========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExactSearchField {
    All,
    Title,
    Author,
    Isbn,
    Tag,
    Source,
    Content,
}

impl ExactSearchField {
    pub fn parse(raw: Option<&str>) -> Result<Self, ApiError> {
        match raw.unwrap_or("all").trim().to_ascii_lowercase().as_str() {
            "" | "all" => Ok(Self::All),
            "title" => Ok(Self::Title),
            "author" => Ok(Self::Author),
            "isbn" => Ok(Self::Isbn),
            "tag" | "tags" => Ok(Self::Tag),
            "source" => Ok(Self::Source),
            "content" => Ok(Self::Content),
            other => Err(ApiError::bad_request(format!(
                "不支持的精确搜索范围：{}（可选 all/title/author/tag/source/content）",
                other
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Title => "title",
            Self::Author => "author",
            Self::Isbn => "isbn",
            Self::Tag => "tag",
            Self::Source => "source",
            Self::Content => "content",
        }
    }
}

#[derive(Debug, Clone)]
struct ExactBlock {
    id: String,
    original: String,
    original_lower: String,
    translated: String,
    translated_lower: String,
}

#[derive(Debug, Clone)]
struct ExactChapter {
    id: String,
    title: String,
    title_lower: String,
    blocks: Vec<ExactBlock>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExactMatchedBook {
    pub id: String,
    pub title: String,
    pub author: String,
    #[serde(skip_serializing)]
    pub isbn: String,
    #[serde(rename="public_tags",skip_serializing_if="Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if="String::is_empty")]
    pub public_source: String,
    pub local: bool,
    pub match_fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExactSearchHit {
    pub book_id: String,
    pub book_title: String,
    pub book_author: String,
    #[serde(skip_serializing)]
    pub isbn: String,
    pub local: bool,
    #[serde(rename="public_tags",skip_serializing_if="Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if="String::is_empty")]
    pub public_source: String,
    pub chapter_id: String,
    pub chapter_title: String,
    pub block_id: String,
    pub side: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExactSearchResponse {
    pub mode: String,
    pub field: String,
    pub query: String,
    pub terms: Vec<String>,
    pub tags: Vec<String>,
    pub matched_book_ids: Vec<String>,
    pub book_ids: Vec<String>,
    pub matched_books: Vec<ExactMatchedBook>,
    pub hits: Vec<ExactSearchHit>,
    pub total_books: usize,
    pub total_hits: usize,
    pub truncated: bool,
}

pub struct ExactSearchEngine;

impl Default for ExactSearchEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ExactSearchEngine {
    pub fn new() -> Self {
        Self
    }

    fn load_book_chapters(
        &self,
        folder: &Path,
        edition: &str,
        local: bool,
        direct_view: bool,
    ) -> Arc<Vec<ExactChapter>> {
        // Cache only within an immutable request snapshot for now. External
        // git updates and malformed symlinks must never expose stale content.
        let data_dir = folder.join("数据");
        let site_chapters = if local || direct_view {
            None
        } else {
            let Ok(stored)=load_site_book_stored(folder) else { return Arc::new(Vec::new()); };
            Some(stored.toc.into_iter().map(|c|c.id).collect::<HashSet<String>>())
        };
        let files = chapter_paths(folder);
        let mut tr_cache: HashMap<PathBuf, BTreeMap<String, String>> = HashMap::new();
        let mut chapters = Vec::with_capacity(files.len());

        for f in &files {
            let Some(fname) = f.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(stem) = f.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if site_chapters.as_ref().is_some_and(|ids|!ids.contains(stem)){continue;}
            let Ok(src) = load_json(f) else {
                continue;
            };
            let tr = if local {
                edition_text(&data_dir, edition, fname, &mut tr_cache).unwrap_or_default()
            } else {
                let dst = data_dir.join(edition).join(fname);
                if dst.is_file() && canonical_inside(&dst,folder).is_some() {
                    load_json_typed::<BTreeMap<String, String>>(&dst).unwrap_or_default()
                } else {
                    BTreeMap::new()
                }
            };
            let raw = raw_blocks(&src);
            let title: String = chapter_title(raw, &tr)
                .or_else(|| {
                    src.as_object()
                        .and_then(|o| o.get("title"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                })
                .unwrap_or_else(|| stem.to_string())
                .chars()
                .take(110)
                .collect();

            let mut blocks = Vec::with_capacity(raw.len());
            for b in raw {
                let Some(obj) = b.as_object() else {
                    continue;
                };
                let Some(id) = obj.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let orig = obj
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let trans = tr.get(id).cloned().unwrap_or_default();
                if orig.is_empty() && trans.is_empty() {
                    continue;
                }
                blocks.push(ExactBlock {
                    id: id.to_string(),
                    original_lower: orig.to_lowercase(),
                    original: orig,
                    translated_lower: trans.to_lowercase(),
                    translated: trans,
                });
            }

            chapters.push(ExactChapter {
                id: stem.to_string(),
                title_lower: title.to_lowercase(),
                title,
                blocks,
            });
        }

        Arc::new(chapters)
    }

    fn scan_book_content(
        &self,
        folder: &Path,
        book: &BookSummary,
        terms: &[String],
    ) -> (bool, Vec<ExactSearchHit>) {
        let chapters = self.load_book_chapters(folder, &book.edition, book.local, book.direct_view);
        let mut book_hits: Vec<ExactSearchHit> = Vec::new();
        let mut content_matched = false;

        'chapters: for ch in chapters.iter() {
            if terms.iter().all(|t| ch.title_lower.contains(t.as_str())) {
                content_matched = true;
                if let Some(first_blk) = ch.blocks.first() {
                    if book_hits.len() < EXACT_MAX_HITS_PER_BOOK {
                        book_hits.push(ExactSearchHit {
                            book_id: book.id.clone(),
                            book_title: book.title.clone(),
                            book_author: book.author.clone(),
                            isbn: String::new(),
                            local: book.local,
                            tags: book.public_tags.clone(),
                            public_source: book.public_source.clone(),
                            chapter_id: ch.id.clone(),
                            chapter_title: ch.title.clone(),
                            block_id: first_blk.id.clone(),
                            side: "title".to_string(),
                            snippet: build_snippet(&ch.title, terms),
                        });
                    }
                }
            }

            for blk in &ch.blocks {
                let tr_match = !blk.translated_lower.is_empty()
                    && terms.iter().all(|t| blk.translated_lower.contains(t.as_str()));
                let orig_match = !tr_match
                    && !blk.original_lower.is_empty()
                    && terms.iter().all(|t| blk.original_lower.contains(t.as_str()));
                let cross_match = !tr_match
                    && !orig_match
                    && terms.len() > 1
                    && terms.iter().all(|t| {
                        blk.translated_lower.contains(t.as_str())
                            || blk.original_lower.contains(t.as_str())
                            || ch.title_lower.contains(t.as_str())
                    });

                if tr_match || orig_match || cross_match {
                    content_matched = true;
                    if book_hits.len() >= EXACT_MAX_HITS_PER_BOOK {
                        break 'chapters;
                    }
                    let (side, source_text) = if tr_match {
                        ("translation", blk.translated.as_str())
                    } else if orig_match {
                        ("original", blk.original.as_str())
                    } else if !blk.translated.is_empty() {
                        ("translation", blk.translated.as_str())
                    } else {
                        ("original", blk.original.as_str())
                    };
                    book_hits.push(ExactSearchHit {
                        book_id: book.id.clone(),
                        book_title: book.title.clone(),
                        book_author: book.author.clone(),
                        isbn: String::new(),
                        local: book.local,
                        tags: book.public_tags.clone(),
                            public_source: book.public_source.clone(),
                        chapter_id: ch.id.clone(),
                        chapter_title: ch.title.clone(),
                        block_id: blk.id.clone(),
                        side: side.to_string(),
                        snippet: build_snippet(source_text, terms),
                    });
                }
            }
        }

        (content_matched, book_hits)
    }

    pub fn search(
        &self,
        visible_candidates: &[(PathBuf, BookSummary)],
        query: &str,
        field: ExactSearchField,
        required_tags: &[String],
        shelf_filter: Option<&str>,
        limit: Option<usize>,
    ) -> ExactSearchResponse {
        let q_trimmed = query.trim().to_string();
        let terms: Vec<String> = q_trimmed
            .split_whitespace()
            .map(|t| t.trim().to_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let norm_tags:Vec<String> = required_tags.iter().take(12)
            .map(|t|t.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|t|!t.is_empty()).collect();
        let max_hits = limit
            .unwrap_or(EXACT_DEFAULT_LIMIT)
            .clamp(1, EXACT_MAX_LIMIT);

        let eligible: Vec<&(PathBuf, BookSummary)> = visible_candidates
            .iter()
            .filter(|(_, book)| {
                if let Some(sh) = shelf_filter {
                    if sh == "local" && !book.local {
                        return false;
                    }
                    if sh == "site" && book.local {
                        return false;
                    }
                }
                norm_tags.is_empty() || norm_tags.iter().all(|t| book.public_tags.contains(t))
            })
            .collect();

        if terms.is_empty() {
            let matched_books: Vec<ExactMatchedBook> = eligible
                .iter()
                .map(|(_, book)| ExactMatchedBook {
                    id: book.id.clone(),
                    title: book.title.clone(),
                    author: book.author.clone(),
                    isbn: String::new(),
                    tags: book.public_tags.clone(),
                            public_source: book.public_source.clone(),
                    local: book.local,
                    match_fields: Vec::new(),
                })
                .collect();
            let matched_book_ids: Vec<String> = matched_books.iter().map(|b| b.id.clone()).collect();
            let total_books = matched_book_ids.len();
            return ExactSearchResponse {
                mode: "exact".to_string(),
                field: field.as_str().to_string(),
                query: q_trimmed,
                terms,
                tags: norm_tags,
                matched_book_ids: matched_book_ids.clone(),
                book_ids: matched_book_ids,
                matched_books,
                hits: Vec::new(),
                total_books,
                total_hits: 0,
                truncated: false,
            };
        }

        let scan_content = matches!(field, ExactSearchField::All | ExactSearchField::Content);

        let evaluate_one = |folder: &Path, book: &BookSummary| -> Option<(u8, ExactMatchedBook, Vec<ExactSearchHit>)> {
            let mut match_fields: Vec<String> = Vec::new();
            let mut rank_weight: u8 = 0;

            if matches!(field, ExactSearchField::All | ExactSearchField::Title) {
                let title_lower = book.title.to_lowercase();
                if terms.iter().all(|t| title_lower.contains(t.as_str())) {
                    match_fields.push("书名".to_string());
                    rank_weight |= 4;
                }
            }

            if matches!(field, ExactSearchField::All | ExactSearchField::Author)
                && !book.author.trim().is_empty()
            {
                let author_lower = book.author.to_lowercase();
                if terms.iter().all(|t| author_lower.contains(t.as_str())) {
                    match_fields.push("作者".to_string());
                    rank_weight |= 2;
                }
            }

            // Only explicitly public tags/source participate in catalog search.
            if matches!(field, ExactSearchField::All | ExactSearchField::Tag)
                && terms.iter().all(|t|book.public_tags.iter().any(|tag|tag.to_lowercase().contains(t.as_str()))) {
                match_fields.push("标签".to_string());
                rank_weight |= 2;
            }
            if matches!(field, ExactSearchField::All | ExactSearchField::Source)
                && terms.iter().all(|t|book.public_source.to_lowercase().contains(t.as_str())) {
                match_fields.push("来源".to_string());
                rank_weight |= 2;
            }

            let mut book_hits = Vec::new();
            if scan_content {
                let (content_matched, found_hits) = self.scan_book_content(folder, book, &terms);
                if content_matched {
                    match_fields.push("正文".to_string());
                    rank_weight |= 1;
                    book_hits = found_hits;
                }
            }

            if match_fields.is_empty() {
                None
            } else {
                Some((
                    rank_weight,
                    ExactMatchedBook {
                        id: book.id.clone(),
                        title: book.title.clone(),
                        author: book.author.clone(),
                        isbn: String::new(),
                        tags: book.public_tags.clone(),
                            public_source: book.public_source.clone(),
                        local: book.local,
                        match_fields,
                    },
                    book_hits,
                ))
            }
        };

        let mut results: Vec<Option<(u8, ExactMatchedBook, Vec<ExactSearchHit>)>> =
            (0..eligible.len()).map(|_| None).collect();

        if scan_content && eligible.len() > 1 {
            let workers = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .min(2)
                .min(eligible.len());
            let next = std::sync::atomic::AtomicUsize::new(0);
            let out_mutex = std::sync::Mutex::new(&mut results);
            std::thread::scope(|s| {
                for _ in 0..workers {
                    s.spawn(|| loop {
                        let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if idx >= eligible.len() {
                            break;
                        }
                        let (folder, book) = eligible[idx];
                        let item = evaluate_one(folder, book);
                        if let Ok(mut guard) = out_mutex.lock() {
                            guard[idx] = item;
                        }
                    });
                }
            });
        } else {
            for (idx, (folder, book)) in eligible.iter().enumerate() {
                results[idx] = evaluate_one(folder, book);
            }
        }

        let mut ranked_entries: Vec<(u8, ExactMatchedBook, Vec<ExactSearchHit>)> =
            results.into_iter().flatten().collect();

        // Prioritize direct metadata matches (ISBN > Title > Author > Content) while keeping stable order.
        ranked_entries.sort_by(|a, b| b.0.cmp(&a.0));

        let mut matched_books = Vec::with_capacity(ranked_entries.len());
        let mut hits: Vec<ExactSearchHit> = Vec::new();
        let mut truncated = false;

        for (_, mb, book_hits) in ranked_entries {
            matched_books.push(mb);
            for h in book_hits {
                if hits.len() < max_hits {
                    hits.push(h);
                } else {
                    truncated = true;
                }
            }
        }

        let matched_book_ids: Vec<String> = matched_books.iter().map(|b| b.id.clone()).collect();
        let total_books = matched_book_ids.len();
        let total_hits = hits.len();

        ExactSearchResponse {
            mode: "exact".to_string(),
            field: field.as_str().to_string(),
            query: q_trimmed,
            terms,
            tags: norm_tags,
            matched_book_ids: matched_book_ids.clone(),
            book_ids: matched_book_ids,
            matched_books,
            hits,
            total_books,
            total_hits,
            truncated,
        }
    }
}

/// Safely extracts a context snippet around the earliest matching term on Unicode char boundaries.
pub fn build_snippet(text: &str, terms: &[String]) -> String {
    let cleaned: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = cleaned.chars().collect();
    if chars.is_empty() {
        return String::new();
    }

    let lower_chars: Vec<String> = chars.iter().map(|c| c.to_lowercase().to_string()).collect();
    let mut byte_to_char: Vec<(usize, usize)> = Vec::with_capacity(chars.len());
    let mut lower_full = String::new();
    for (ci, lc) in lower_chars.iter().enumerate() {
        byte_to_char.push((lower_full.len(), ci));
        lower_full.push_str(lc);
    }

    let mut first_char_pos: Option<usize> = None;
    for term in terms {
        if let Some(bpos) = lower_full.find(term.as_str()) {
            let ci = match byte_to_char.binary_search_by_key(&bpos, |&(b, _)| b) {
                Ok(idx) => byte_to_char[idx].1,
                Err(idx) => byte_to_char
                    .get(idx.saturating_sub(1))
                    .map(|x| x.1)
                    .unwrap_or(0),
            };
            first_char_pos = Some(match first_char_pos {
                Some(prev) => prev.min(ci),
                None => ci,
            });
        }
    }

    let anchor = first_char_pos.unwrap_or(0);
    let start = anchor.saturating_sub(32);
    let end = (anchor + 96).min(chars.len());

    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    for &c in &chars[start..end] {
        out.push(c);
    }
    if end < chars.len() {
        out.push('…');
    }
    out
}
