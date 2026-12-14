use std::{collections::HashMap, fs};

use serde::Deserialize;

use crate::category::Category;
use indexmap::IndexMap;

use super::{get_assets_base_path, load_recents};

#[derive(Debug, Deserialize, Clone)]
pub struct EmojiDetail {
    pub emoji: String,
    pub name: String,
    #[serde(default)]
    pub keywords: Vec<String>,
}

// This struct maps the object containing dynamic subclasses
#[derive(Debug, Deserialize)]
struct CategoryWrapper {
    #[serde(flatten)]
    pub subcategory: IndexMap<String, Vec<EmojiDetail>>,
}

#[derive(Debug, Deserialize)]
struct EmojisByCategoryJsonRoot {
    pub emojis: IndexMap<String, CategoryWrapper>,
}

#[derive(Debug, Deserialize)]
pub struct EmojisListJsonRoot {
    pub emojis: Vec<EmojiDetail>,
}

pub fn load_emoji_for_category(
) -> Result<(HashMap<Category, Vec<String>>, Category), Box<dyn std::error::Error>> {
    let assets_base_path = get_assets_base_path()?;
    let json_path = assets_base_path.join("categories.min.json");
    let raw = fs::read_to_string(&json_path).map_err(|e| Box::new(e))?;

    let root: EmojisByCategoryJsonRoot = serde_json::from_str(&raw).map_err(|e| Box::new(e))?;

    let mut categorized_emojis: HashMap<Category, Vec<String>> = HashMap::new();

    let recent_data = load_recents()?;
    categorized_emojis.insert(Category::Recents, recent_data.emojis.into());

    // Iterate over the top-level categories from the JSON
    for (json_category_name, dynamic_subclasses_wrapper) in root.emojis {
        for (_subclass_name, emoji_details_vec) in dynamic_subclasses_wrapper.subcategory {
            let target_category = match json_category_name.as_str() {
                "Smileys & Emotion" | "People & Body" => Some(Category::SmileysAndEmotion),
                "Component" => None,
                "Animals & Nature" => Some(Category::AnimalsAndNature),
                "Food & Drink" => Some(Category::FoodAndDrink),
                "Travel & Places" => Some(Category::TravelAndPlaces),
                "Activities" => Some(Category::Activities),
                "Objects" => Some(Category::Objects),
                "Symbols" => Some(Category::Symbols),
                "Flags" => Some(Category::Flags),
                _ => {
                    eprintln!(
                        "Warning: Unknown or unmapped JSON category: {}",
                        json_category_name
                    );
                    None
                }
            };

            if let Some(category) = target_category {
                let emoji_list = categorized_emojis.entry(category).or_insert_with(Vec::new);
                for emoji_detail in emoji_details_vec {
                    emoji_list.push(emoji_detail.emoji);
                }
            }
        }
    }

    // If Recents has at least one emoji, return that category. Otherwise, return the first available category with emojis
    let initial_category = if categorized_emojis
        .get(&Category::Recents)
        .map_or(false, |v| !v.is_empty())
    {
        Category::Recents
    } else {
        categorized_emojis
            .keys()
            .next()
            .cloned()
            .unwrap_or(Category::SmileysAndEmotion)
    };
    Ok((categorized_emojis, initial_category))
}

const MIN_SEARCH_LENGTH_RETURN: usize = 20;

// --- Tokenization -----------------------------------------------------------
// Names and keywords are lowercase phrases ("loudly crying face",
// "heart-eyes"). Separators are normalized to spaces and the text is split
// into tokens; the joined phrase is kept for exact-phrase lookup.

fn tokenize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace('-', " ")
        .replace('&', " and ")
        .replace(',', " ")
        .split_whitespace()
        .map(|s| s.to_string())
        .collect()
}

/// "face" is in >10% of names; such tokens still match but rank below a
/// token that only a handful of emojis carry. Both tiers use the same map.
fn frequency_penalty(token_freq: &HashMap<String, usize>, total: usize, token: &str) -> i32 {
    let n = token_freq.get(token).copied().unwrap_or(0) as f32;
    if total == 0 || n == 0.0 {
        return 0;
    }
    let freq = n / total as f32;
    if freq > 0.3 {
        50
    } else if freq > 0.1 {
        20
    } else {
        0
    }
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    // classic ordered-characters fuzzy check ("hppy" ~ "happy")
    let mut chars = haystack.chars();
    needle.chars().all(|want| chars.any(|c| c == want))
}

/// One indexed emoji: name tokens/phrase plus keyword tokens/phrases.
struct IndexedEmoji {
    emoji: String,
    name_phrase: String,
    name_tokens: Vec<String>,
    keyword_phrases: Vec<String>, // lowercased, hyphens kept for phrase compare
    keyword_tokens: Vec<String>,
}

fn build_index(all: &EmojisListJsonRoot) -> Vec<IndexedEmoji> {
    all.emojis
        .iter()
        .map(|e| {
            let name_phrase = e.name.to_lowercase();
            let mut keyword_phrases = Vec::new();
            let mut keyword_tokens = Vec::new();
            for kw in &e.keywords {
                let kw_lower = kw.to_lowercase();
                keyword_phrases.push(kw_lower.clone());
                keyword_tokens.extend(tokenize(&kw_lower));
            }
            IndexedEmoji {
                emoji: e.emoji.clone(),
                name_phrase,
                name_tokens: tokenize(&e.name),
                keyword_phrases,
                keyword_tokens,
            }
        })
        .collect()
}

#[derive(Debug, Clone)]
struct ScoredEmoji {
    emoji: String,
    score: i32,
    matched_tokens: usize,
    /// lower = better; preserves list.min.json order on score ties
    index: usize,
}

/// Search emojis by name and keywords.
///
/// Each emoji is indexed by its name and its keyword list (see
/// tools/generate_emoji_data.py), so a query matches words that do not
/// appear in the name — e.g. "sad" finds crying and pensive faces whose
/// keyword list contains "sad".
///
/// Scoring per query token (best tier wins per token):
///   name exact token 1000 > name phrase 900 > keyword exact 800
///   > prefix (name 600 / keyword 550) > substring (name 400 / keyword 350)
///   > subsequence-fuzzy (name 200 / keyword 180)
/// Multi-token queries require every token to match, with bonuses for
/// all-match and consecutive phrase hits. Common tokens ("face") are
/// penalized by frequency so specific hits rank higher.
pub fn find_emoji_by_name(
    name: &str,
    all_emojis_in_memory: &EmojisListJsonRoot,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let query_lower = name.to_lowercase().trim().to_string();
    if query_lower.is_empty() {
        return Ok(Vec::new());
    }

    let query_tokens: Vec<String> = tokenize(&query_lower)
        .into_iter()
        .filter(|s| s.len() >= 2 || query_lower.len() < 2)
        .collect();
    if query_tokens.is_empty() {
        return Ok(Vec::new());
    }
    // phrase form keeps original separators normalized to single spaces
    let query_phrase = query_tokens.join(" ");

    let index = build_index(all_emojis_in_memory);
    let total = index.len();

    // Document frequency across name+keyword tokens (for the generic penalty)
    let mut freq: HashMap<String, usize> = HashMap::new();
    for e in &index {
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for t in e.name_tokens.iter().chain(e.keyword_tokens.iter()) {
            if seen.insert(t.as_str()) {
                *freq.entry(t.clone()).or_insert(0) += 1;
            }
        }
    }
    let penalty: i32 = query_tokens
        .iter()
        .map(|t| frequency_penalty(&freq, total, t))
        .sum();

    let mut scored: Vec<ScoredEmoji> = Vec::new();
    let mut seen_emoji: std::collections::HashSet<String> = std::collections::HashSet::new();

    for (idx, e) in index.iter().enumerate() {
        if !seen_emoji.insert(e.emoji.clone()) {
            continue;
        }
        let mut score: i32 = 0;
        let mut matched = 0usize;

        for q in &query_tokens {
            let best: i32 = if e.name_tokens.iter().any(|t| t == q) {
                1000
            } else if e.keyword_tokens.iter().any(|t| t == q) {
                800
            } else if q.len() >= 3 && e.name_tokens.iter().any(|t| t.starts_with(q.as_str())) {
                600
            } else if q.len() >= 3 && e.keyword_tokens.iter().any(|t| t.starts_with(q.as_str())) {
                550
            } else if q.len() >= 3 && e.name_tokens.iter().any(|t| t.contains(q.as_str())) {
                400
            } else if q.len() >= 3 && e.keyword_tokens.iter().any(|t| t.contains(q.as_str())) {
                350
            } else if q.len() >= 3
                && (e.name_tokens.iter().any(|t| is_subsequence(q, t))
                    || e.name_phrase.contains(q.as_str()))
            {
                200
            } else if q.len() >= 3 && e.keyword_tokens.iter().any(|t| is_subsequence(q, t)) {
                180
            } else {
                0
            };
            if best > 0 {
                matched += 1;
                score += best;
            }
        }

        if matched == 0 {
            continue;
        }
        // Full matches are boosted and partial matches demoted here;
        // partials are dropped entirely after scoring if a full match
        // exists (see below).

        if matched == query_tokens.len() {
            score += 1000; // all tokens matched
        } else if query_tokens.len() > 1 {
            score -= 500 * (query_tokens.len() - matched) as i32;
        }

        // Consecutive-phrase hits ("grinning face with big eyes")
        if query_tokens.len() >= 2 {
            if e.name_phrase.replace('-', " ").contains(&query_phrase) {
                score += 900;
            } else if e
                .keyword_phrases
                .iter()
                .any(|k| k.replace('-', " ") == query_phrase)
            {
                score += 700;
            }
        } else if e.name_phrase == query_phrase {
            score += 900; // query is the exact short name
        }

        score -= penalty;
        if score > 0 {
            scored.push(ScoredEmoji {
                emoji: e.emoji.clone(),
                score,
                matched_tokens: matched,
                index: idx,
            });
        }
    }

    // Multi-token queries are conjunctive: when at least one emoji matched
    // every token, partial matches are dropped. Single-token queries are
    // unaffected.
    if query_tokens.len() > 1 && scored.iter().any(|s| s.matched_tokens == query_tokens.len()) {
        scored.retain(|s| s.matched_tokens == query_tokens.len());
    }

    scored.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then(b.matched_tokens.cmp(&a.matched_tokens))
            .then(a.index.cmp(&b.index))
    });

    scored.truncate(MIN_SEARCH_LENGTH_RETURN);
    Ok(scored.into_iter().map(|s| s.emoji).collect())
}

pub fn load_all_emojis() -> Result<EmojisListJsonRoot, Box<dyn std::error::Error>> {
    let assets_base_path = get_assets_base_path()?;
    let json_path = assets_base_path.join("list.min.json");
    let raw = fs::read_to_string(&json_path).map_err(|e| Box::new(e))?;

    // Keywords are stored per-emoji in list.min.json (see
    // tools/generate_emoji_data.py). Files without keywords deserialize
    // with empty lists and search falls back to name matching.
    let root: EmojisListJsonRoot = serde_json::from_str(&raw).map_err(|e| Box::new(e))?;
    Ok(root)
}

#[cfg(test)]
mod search_tests {
    use super::*;
    use std::path::PathBuf;

    fn load_root_with_keywords() -> EmojisListJsonRoot {
        let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets");
        let list_raw = fs::read_to_string(assets.join("list.min.json")).unwrap();
        let root: EmojisListJsonRoot = serde_json::from_str(&list_raw).unwrap();
        // Keywords are stored per-emoji in list.min.json (see
        // tools/generate_emoji_data.py). Fail if any entry has none.
        let bare: Vec<&str> = root
            .emojis
            .iter()
            .filter(|e| e.keywords.is_empty())
            .map(|e| e.name.as_str())
            .collect();
        assert!(
            bare.is_empty(),
            "{} emojis ship without keywords (regenerate with tools/generate_emoji_data.py): {:?}",
            bare.len(),
            &bare[..bare.len().min(10)]
        );
        root
    }

    fn search(root: &EmojisListJsonRoot, q: &str) -> Vec<String> {
        find_emoji_by_name(q, root).unwrap()
    }

    #[test]
    fn sad_finds_keyword_family_not_just_name() {
        let root = load_root_with_keywords();
        let r = search(&root, "sad");
        assert!(r.contains(&"😥".to_string()), "sad -> {r:?}");
        for emo in ["😢", "😭", "😔", "🙁", "😞", "💔"] {
            assert!(r.contains(&emo.to_string()), "sad missing {emo}: {r:?}");
        }
        assert!(r.len() <= 20);
    }

    #[test]
    fn happy_works_with_zero_name_hits() {
        let root = load_root_with_keywords();
        let r = search(&root, "happy");
        assert!(!r.is_empty());
        for emo in ["🙂", "😀", "😄"] {
            assert!(r.contains(&emo.to_string()), "happy missing {emo}: {r:?}");
        }
    }

    #[test]
    fn love_and_smile_keyword_families() {
        let root = load_root_with_keywords();
        let love = search(&root, "love");
        for emo in ["😍", "🥰"] {
            assert!(love.contains(&emo.to_string()), "love missing {emo}: {love:?}");
        }
        let smile = search(&root, "smile");
        assert!(smile.contains(&"🙂".to_string()), "smile: {smile:?}");
    }

    #[test]
    fn exact_name_phrase_ranks_first() {
        let root = load_root_with_keywords();
        let r = search(&root, "grinning face with big eyes");
        assert_eq!(r.first().map(|s| s.as_str()), Some("😃"), "phrase: {r:?}");
        let r2 = search(&root, "grinning face");
        assert!(r2.contains(&"😀".to_string()), "grinning face: {r2:?}");
    }

    #[test]
    fn multi_token_and_semantics() {
        let root = load_root_with_keywords();
        let r = search(&root, "crying face");
        assert!(r.contains(&"😢".to_string()), "crying face: {r:?}");
        assert!(r.contains(&"😭".to_string()), "crying face: {r:?}");
    }

    #[test]
    fn typo_prefix_and_empty() {
        let root = load_root_with_keywords();
        let prefix = search(&root, "smil");
        assert!(prefix.contains(&"🙂".to_string()), "smil: {prefix:?}");
        assert!(search(&root, "").is_empty());
        assert!(search(&root, "   ").is_empty());
        assert!(search(&root, "zzzzqqqq").is_empty());
    }
}
